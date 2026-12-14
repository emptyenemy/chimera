//! One FIFO for edits and commands, a separate reader for view snapshots.
//! A generation number prevents late reads from undoing newer changes.
use super::{
    console::{Console, Invocation},
    editor::{Buffer, Draft},
    menu::*,
    *,
};
use anyhow::{bail, ensure};
use crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::Write,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};

pub(super) enum Mode {
    Menu,
    Picker(String, Rows),
    Hosts(String, BTreeSet<String>),
    Prompt(Prompt, Buffer),
    Confirm(String, Box<Action>),
    Console,
    Editor(String),
    Report(String, String, Option<Vec<String>>),
}

enum Job {
    Execute(Vec<String>),
    Console(Invocation),
    ListLoad(String, u64),
    ListSave(String, String, String),
    Preview(String),
    App(String, bool),
    ToggleList(String, String),
    Start,
}
impl Job {
    fn run(&self, ctx: &Context) -> Result<Value> {
        match self {
            Job::Execute(a) => command(ctx, a),
            Job::Console(inv) => inv.run(ctx).map(Value::String),
            Job::ListLoad(name, _) => command(ctx, &args(&["lists", "show", name])),
            Job::ListSave(name, text, previous) => {
                let mut file = tempfile::NamedTempFile::new()?;
                file.write_all(text.as_bytes())?;
                file.flush()?;
                let Some(path) = file.path().to_str() else {
                    bail!("UTF-8")
                };
                command(
                    ctx,
                    &args(&[
                        "lists",
                        "save",
                        name,
                        "--file",
                        path,
                        "--if-hash",
                        &crate::lists::content_hash(previous.as_bytes()),
                    ]),
                )
            }
            Job::Preview(id) => command(ctx, &args(&["config", "restore-preview", id])),
            Job::App(name, add) => patch(ctx, "proxy", "apps", name, Some(*add)),
            Job::ToggleList(group, name) => patch(ctx, group, "lists", name, None),
            Job::Start => command(ctx, &args(&["start"])),
        }
    }
    fn long(&self) -> bool {
        match self {
            Job::Execute(a) => a.starts_with(&args(&["fix", "run"])),
            Job::Console(c) => c.name == "fix run",
            _ => false,
        }
    }
}

// Read after the previous queued write completes, so fast additions are
// cumulative and a failed addition never appears in a later write.
fn patch(ctx: &Context, group: &str, key: &str, name: &str, want: Option<bool>) -> Result<Value> {
    let state = command(ctx, &args(&[group, "state"]))?;
    ensure!(
        state[key].is_array(),
        "{}",
        tr(ctx, "editor.invalid_response")
    );
    let mut list = names(&state[key]);
    let found = list.iter().position(|v| v.eq_ignore_ascii_case(name));
    match (found, want) {
        (Some(i), None | Some(false)) => {
            list.remove(i);
        }
        (None, None | Some(true)) => list.push(name.into()),
        _ => return Ok(state),
    }
    let mut a = args(&[group, key]);
    a.extend(list);
    command(ctx, &a)
}

enum Response {
    Snapshot(u64, Result<Value>),
    Done(Job, Result<Value>),
}

fn snapshot(ctx: &Context, section: &str, log: &str) -> Result<Value> {
    let mut data = json!({"status":command(ctx,&args(&["status"]))?});
    let mut reads = vec![("trial", "trial state"), ("fix", "fix status")];
    let log_args = format!("logs {log} --tail 1000");
    match section {
        "strategies" => reads.push(("strategies", "winws strategies")),
        "lists" => reads.push(("lists", "lists show")),
        "hosts" => reads.push(("hosts", "hosts overview")),
        "dns" => reads.push(("dns", "dns state")),
        "tg" if data["status"]["tg"]["running"] == true => reads.push(("stats", "tg stats")),
        "settings" => reads.extend([("config", "config get"), ("verified", "config verified")]),
        "fix" => reads.push(("services", "fix services")),
        "logs" => reads.push(("logs", &log_args)),
        _ => {}
    }
    for (key, cmd) in reads {
        let parts = cmd
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        match command(ctx, &parts) {
            Ok(value) => data[key] = value,
            Err(e) => data["error"] = Value::String(e.to_string()),
        }
    }
    Ok(data)
}

pub(super) struct App<'a> {
    pub ctx: &'a Context,
    pub section: &'static str,
    pub mode: Mode,
    pub data: Value,
    pub connected: bool,
    pub note: String,
    pub error: bool,
    pub selected: usize,
    pub scroll: usize,
    pub follow: bool,
    pub console: Console,
    pub drafts: BTreeMap<String, Draft>,
    pub retry_apps: BTreeSet<String>,
    pub search: String,
    pub adapter: String,
    pub log: &'static str,
    pub quit: bool,
    previous: usize,
    previous_mode: Option<Mode>,
    jobs: VecDeque<Job>,
    running: bool,
    running_fix: bool,
    closing: bool,
    tx: Sender<Response>,
    rx: Receiver<Response>,
    generation: u64,
    polling: bool,
    startup: bool,
    read_seq: u64,
    reading: bool,
    refresh: Instant,
    poll_delay: Duration,
    poll_error: Option<String>,
}

impl<'a> App<'a> {
    pub fn new(ctx: &'a Context) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            ctx,
            section: "home",
            mode: Mode::Menu,
            data: Value::Null,
            connected: false,
            note: tr(ctx, "textual_app.connecting_to_chimera"),
            error: false,
            selected: 0,
            scroll: 0,
            follow: true,
            console: Console::default(),
            drafts: BTreeMap::new(),
            retry_apps: BTreeSet::new(),
            search: String::new(),
            adapter: String::new(),
            log: "winws",
            quit: false,
            previous: 0,
            previous_mode: None,
            jobs: VecDeque::new(),
            running: false,
            running_fix: false,
            closing: false,
            tx,
            rx,
            generation: 0,
            polling: false,
            startup: true,
            read_seq: 0,
            reading: false,
            refresh: Instant::now(),
            poll_delay: Duration::from_secs(1),
            poll_error: None,
        }
    }
    pub fn t(&self, key: &str) -> String {
        tr(self.ctx, key)
    }
    pub fn pending(&self) -> bool {
        self.running || self.running_fix || !self.jobs.is_empty()
    }
    fn invalidate(&mut self) {
        self.refresh = Instant::now();
        self.poll_delay = Duration::from_secs(1);
        self.generation += 1;
    }
    fn message(&mut self, text: String, error: bool) {
        self.note = text;
        self.error = error;
        if error {
            self.closing = false
        }
    }
    fn enqueue(&mut self, job: Job) {
        if job.long() && (self.running_fix || self.jobs.iter().any(Job::long)) {
            self.message(self.ctx.tr("err.autotune.busy"), true);
            return;
        }
        if self.jobs.len() >= 100 && !matches!(job, Job::ListSave(..) | Job::ListLoad(..)) {
            self.message(self.t("console.queue_full"), true);
            return;
        }
        self.jobs.push_back(job);
    }
    // Schedule from completion; a slow backend must not trigger back-to-back reads.
    fn schedule_poll(&mut self, changed: bool) {
        let live = self.connected
            && (self.running_fix
                || self.data["trial"]["active"]["id"].is_string()
                || self.data["fix"]["active"]["phase"] == "running"
                || !items(&self.data["dns"]["trials"]).is_empty()
                || self.section == "logs" && self.follow
                || self.section == "tg" && self.data["status"]["tg"]["running"] == true);
        let max = Duration::from_secs(if self.connected { 8 } else { 4 });
        self.poll_delay = if live || changed {
            Duration::from_secs(1)
        } else {
            (self.poll_delay * 2).min(max)
        };
        self.refresh = Instant::now() + self.poll_delay;
    }

    fn accept_snapshot(&mut self, result: Result<Value>) -> bool {
        let data = match result {
            Ok(data) => data,
            Err(e) => {
                let was_connected = self.connected;
                self.connected = false;
                let key = e.to_string();
                if self.startup && key == "cli.err.not_running" {
                    self.enqueue(Job::Start);
                    self.message(
                        self.t("remote.chimera_is_not_running_starting_it_in_the_tray"),
                        false,
                    );
                    return true;
                }
                let message = if self.data.is_null() || key != "cli.err.not_running" {
                    crate::diagnostics::mask(&self.ctx.tr(&key))
                } else {
                    self.t("textual_app.no_connection_to_chimera_showing_the_last_known")
                };
                if !was_connected && self.poll_error.as_ref() == Some(&message) {
                    return false;
                }
                self.poll_error = Some(message.clone());
                self.message(message, true);
                return true;
            }
        };
        if self.connected && self.data == data {
            return false;
        }
        let reconnecting = !self.connected && !self.data.is_null();
        let recovered = self.poll_error.take().is_some_and(|last| last == self.note);
        if recovered || !self.connected && (!self.error || self.data.is_null()) {
            self.message(
                self.t(if reconnecting {
                    "textual_app.connection_to_chimera_restored"
                } else {
                    "textual_app.connected_to_chimera"
                }),
                false,
            );
        }
        self.connected = true;

        if !self.follow
            && self.section == "logs"
            && matches!(self.mode, Mode::Menu)
            && let Some(line) = items(&self.data["logs"]["lines"]).get(self.scroll)
        {
            self.scroll = items(&data["logs"]["lines"])
                .iter()
                .enumerate()
                .filter(|(_, l)| l == &line)
                .min_by_key(|(i, _)| i.abs_diff(self.scroll))
                .map_or(0, |(i, _)| i);
        }
        let selection = self.selected_list();
        self.data = data;
        if let Some(name) = selection
            && let Some(i) = items(&self.data["lists"])
                .iter()
                .position(|v| v["name"] == name)
        {
            self.selected = i;
        }
        let group = if self.section == "strategies" {
            "winws"
        } else {
            self.section
        };
        if let Some(error) = self.data["error"].as_str().or_else(|| {
            self.data["status"][group]["error"]
                .as_str()
                .filter(|s| !s.is_empty())
        }) {
            let text = crate::diagnostics::mask(&self.ctx.tr(error));
            self.poll_error = Some(text.clone());
            self.message(text, true);
        }
        true
    }

    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        while let Ok(response) = self.rx.try_recv() {
            match response {
                Response::Snapshot(g, result) => {
                    self.polling = false;
                    if g != self.generation {
                        continue;
                    }
                    let updated = self.accept_snapshot(result);
                    self.schedule_poll(updated);
                    changed |= updated;
                    self.startup = false;
                }
                Response::Done(job, result) => {
                    if job.long() {
                        self.running_fix = false
                    } else {
                        self.running = false
                    }
                    self.invalidate();
                    self.finish(job, result);
                    changed = true;
                }
            }
        }
        if !self.running
            && let Some(job) = self.jobs.pop_front()
        {
            self.invalidate();
            let sender = self.tx.clone();
            let ctx = self.ctx.clone();
            if job.long() {
                self.running_fix = true
            } else {
                self.running = true
            }
            thread::spawn(move || {
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.run(&ctx)))
                        .unwrap_or_else(|_| {
                            Err(anyhow::anyhow!(tr(&ctx, "editor.invalid_response")))
                        });
                let _ = sender.send(Response::Done(job, result));
            });
            changed = true;
        }
        if !self.polling && !self.running && Instant::now() >= self.refresh {
            self.polling = true;
            let (sender, ctx, section, log, gen_id) = (
                self.tx.clone(),
                self.ctx.clone(),
                self.section,
                self.log,
                self.generation,
            );
            thread::spawn(move || {
                let data = std::panic::catch_unwind(|| snapshot(&ctx, section, log))
                    .unwrap_or_else(|_| Err(anyhow::anyhow!(tr(&ctx, "editor.invalid_response"))));
                let _ = sender.send(Response::Snapshot(gen_id, data));
            });
        }
        if self.closing && !self.pending() {
            self.closing = false;
            self.request_quit()
        }
        changed
    }

    fn finish(&mut self, job: Job, result: Result<Value>) {
        if let Job::ListLoad(name, seq) = &job {
            if self.read_seq != *seq || !matches!(&self.mode,Mode::Editor(current) if current==name)
            {
                return;
            }
            self.reading = false;
        }
        if let Job::App(name, true) = &job {
            if result.is_err() {
                self.retry_apps.insert(name.clone());
            } else {
                self.retry_apps.remove(name);
            }
        }
        let v = match result {
            Ok(v) => v,
            Err(e) => {
                let mut text = crate::diagnostics::mask(&self.ctx.tr(&e.to_string()));
                match job {
                    Job::Console(c) => {
                        if c.hidden {
                            text = self.t("console.sensitive_error")
                        }
                        self.console.emit(&text);
                    }
                    Job::ListLoad(name, _) => {
                        let hint = if self.drafts.contains_key(&name) {
                            self.t("editor.retry_load")
                        } else {
                            self.t("editor.invalid_response")
                        };
                        text = format!("{hint} · {text}");
                    }
                    Job::ListSave(name, ..) => {
                        if let Some(d) = self.drafts.get_mut(&name) {
                            d.failed();
                        }
                        text = format!("{} · {text}", self.t("editor.retry_save"));
                    }
                    Job::Execute(a)
                        if a[0] == "explain"
                            && matches!(&self.mode,Mode::Report(_,_,Some(current)) if *current==a) =>
                    {
                        self.mode = Mode::Report(self.t("route.title"), text.clone(), Some(a));
                    }
                    _ => {}
                }
                self.message(crate::diagnostics::mask(&text), true);
                return;
            }
        };
        self.message(self.t("console.done"), false);
        match job {
            Job::Console(_) => {
                self.console.emit(string(&v));
                self.follow = true;
            }
            Job::ListLoad(name, _) => {
                if let Some(text) = v["content"].as_str() {
                    self.drafts.insert(name, Draft::new(text));
                    self.message(self.t("editor.ready"), false);
                } else {
                    self.message(self.t("editor.invalid_response"), true);
                }
            }
            Job::ListSave(name, snapshot, _) => {
                let Some(draft) = self.drafts.get_mut(&name) else {
                    return;
                };
                let errors = items(&v["apply_errors"]);
                if !errors.is_empty() {
                    draft.baseline = snapshot;
                    draft.failed();
                    self.message(
                        self.t("editor.apply_error")
                            .replace("{error}", &console::render(&v["apply_errors"])),
                        true,
                    );
                } else if let Some((next, previous)) = draft.acknowledge(snapshot) {
                    self.enqueue(Job::ListSave(name, next, previous));
                } else if draft.dirty() {
                    draft.closing = false;
                    self.message(self.t("editor.draft_restored"), false);
                } else if draft.closing {
                    draft.closing = false;
                    self.back();
                } else {
                    self.message(self.t("editor.saved"), false);
                }
            }
            Job::Preview(id) => {
                if v["ok"] == true {
                    let mut lines = vec![self.t("verified.confirm").replace("{id}", &id)];
                    for section in items(&v["sections"]) {
                        lines.push(format!(
                            "{}  {}",
                            string(&section["title"]),
                            names(&section["changes"]).join(" · ")
                        ))
                    }
                    lines.extend(names(&v["warnings"]));
                    if v["requires_admin"] == true {
                        lines.push(self.ctx.tr("msg.backup.admin_required"))
                    }
                    self.act(confirm(
                        lines.join("\n"),
                        Action::Run(args(&["config", "restore", &id, "--confirm"])),
                    ));
                } else {
                    self.message(console::render(&v), true)
                }
            }
            Job::Execute(a) => {
                let failed =
                    crate::resolve(&a).is_ok_and(|(action, _)| !crate::cli::succeeded(action, &v));
                if a[0] == "explain" {
                    if matches!(&self.mode,Mode::Report(_,_,Some(current)) if *current==a) {
                        self.mode = Mode::Report(
                            self.t("route.title"),
                            crate::diagnostics::render(self.ctx, "explain", &v),
                            Some(a),
                        );
                    }
                } else if a.starts_with(&args(&["lists", "import-service"])) {
                    if matches!(self.mode, Mode::Menu) {
                        self.open("lists");
                        self.act(Action::List(a[2].clone()));
                    }
                } else if failed
                    || matches!(a[0].as_str(), "fix" | "panic")
                    || a.get(1).is_some_and(|s| {
                        matches!(s.as_str(), "stats" | "link" | "validate" | "verify")
                    })
                {
                    if failed {
                        self.message(self.t("console.failed").replace("{code}", "1"), true)
                    }
                    let text = crate::resolve(&a)
                        .map(|(act, argv)| crate::cli::human(self.ctx, act, &argv, &v))
                        .unwrap_or_else(|_| console::render(&v));
                    if matches!(self.mode, Mode::Menu) {
                        self.overlay(Mode::Report(a.join(" "), text, None))
                    } else if failed {
                        self.message(text, true)
                    }
                }
            }
            _ => {}
        }
    }

    pub fn selected_list(&self) -> Option<String> {
        if self.section != "lists" || !matches!(self.mode, Mode::Menu) {
            return None;
        }
        items(&self.data["lists"]).get(self.selected)?["name"]
            .as_str()
            .map(str::to_owned)
    }
    fn open(&mut self, section: &'static str) {
        self.section = section;
        self.selected = if section == "strategies" { 2 } else { 0 };
        self.scroll = 0;
        self.follow = true;
        self.mode = Mode::Menu;
        self.invalidate();
    }
    fn overlay(&mut self, mode: Mode) {
        if matches!(self.mode, Mode::Menu) {
            self.previous = self.selected
        }
        self.mode = mode;
        self.selected = 0;
        self.scroll = 0;
        self.follow = false;
    }
    fn back(&mut self) {
        if let Some(previous) = self.previous_mode.take() {
            self.mode = previous;
            return;
        }
        match &self.mode {
            Mode::Menu => {
                let index = SECTIONS
                    .iter()
                    .position(|v| *v == self.section)
                    .unwrap_or(0);
                if self.section != "home" {
                    self.open("home");
                    self.selected = index
                }
                return;
            }
            Mode::Editor(name) => {
                self.reading = false;
                self.read_seq += 1;
                if let Some(d) = self.drafts.get_mut(name) {
                    if d.saving {
                        d.closing = true;
                        self.message(self.t("editor.wait_save"), false);
                        return;
                    }
                    if d.dirty() {
                        self.message(self.t("editor.draft_kept").replace("{name}", name), false)
                    } else {
                        self.drafts.remove(name);
                    }
                }
            }
            Mode::Console if self.console.masked => {
                self.console.masked = false;
                self.console.input = Buffer::default()
            }
            _ => {}
        }
        self.selected = self.previous;
        self.mode = Mode::Menu;
        self.scroll = 0;
        self.follow = true;
    }
    fn request_quit(&mut self) {
        if self.pending() {
            self.closing = true;
            self.message(self.t("textual_app.finishing_writes"), false);
            return;
        }
        let names = self
            .drafts
            .iter()
            .filter(|(_, d)| d.dirty())
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        if names.is_empty() {
            self.quit = true
        } else {
            self.act(confirm(
                self.t("editor.quit_confirm")
                    .replace("{names}", &names.join(", ")),
                Action::Quit,
            ))
        }
    }
    fn act(&mut self, action: Action) {
        match action {
            Action::Open(section) => self.open(section),
            Action::Run(a) => {
                if !self.connected {
                    self.message(self.t("remote.no_connection_to_chimera"), true);
                    return;
                }
                if a[0] == "explain" {
                    self.overlay(Mode::Report(
                        self.t("route.title"),
                        self.t("route.loading"),
                        Some(a.clone()),
                    ))
                }
                self.enqueue(Job::Execute(a))
            }
            Action::Pick(title, rows) => self.overlay(Mode::Picker(title, rows)),
            Action::Confirm(title, action) => {
                if matches!(self.mode, Mode::Editor(_) | Mode::Console) {
                    self.previous_mode = Some(std::mem::replace(&mut self.mode, Mode::Menu));
                }
                self.overlay(Mode::Confirm(title, action))
            }
            Action::List(name) => {
                self.overlay(Mode::Picker(name.clone(), self.list_options(&name)))
            }
            Action::Adapter(id) => self.adapter = id,
            Action::Assign(id, names) => self.overlay(Mode::Hosts(id, names)),
            Action::Prompt(p) => self.overlay(Mode::Prompt(
                p,
                Buffer::new(if p == Prompt::Search {
                    self.search.clone()
                } else {
                    String::new()
                }),
            )),
            Action::Edit(name) => {
                self.overlay(Mode::Editor(name.clone()));
                if self.drafts.contains_key(&name) {
                    self.message(self.t("editor.draft_restored"), false)
                } else {
                    self.act(Action::Reload)
                }
            }
            Action::Reload => {
                if let Mode::Editor(name) = &self.mode {
                    self.read_seq += 1;
                    self.reading = true;
                    self.enqueue(Job::ListLoad(name.clone(), self.read_seq));
                    self.message(self.t("editor.loading"), false);
                }
            }
            Action::Preview(id) => self.enqueue(Job::Preview(id)),
            Action::Add(s) => self.enqueue(Job::App(s, true)),
            Action::Remove(s) => self.enqueue(Job::App(s, false)),
            Action::ToggleList(group, name) => self.enqueue(Job::ToggleList(group, name)),
            Action::Quit => self.quit = true,
        }
    }

    fn answer(&mut self, kind: Prompt, value: String) {
        let s = value.trim();
        match kind {
            Prompt::Search => {
                self.search = s.to_owned();
                self.selected = 2;
            }
            _ if s.is_empty() => {}
            Prompt::Service => {
                match crate::lists::run_offline(self.ctx, &args(&["lists", "find", s])) {
                    Ok(found) => {
                        let en = self.ctx.lang == "en";
                        let mut options = Rows::new();
                        for service in items(&found) {
                            let name = string(&service["name"]);
                            let count = items(&service["domains"]).len();
                            if service["local"] == true {
                                options.push((
                                    format!("{name}  ·  {count}  ·  Chimera"),
                                    Action::List(name.into()),
                                ));
                            } else if !items(&found).iter().any(|r| {
                                r["local"] == true && string(&r["name"]).eq_ignore_ascii_case(name)
                            }) {
                                let prompt = if en {
                                    "Import this list from v2fly?"
                                } else {
                                    "Импортировать список из v2fly?"
                                };
                                let preview = items(&service["domains"])
                                    .iter()
                                    .take(6)
                                    .map(string)
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                options.push((
                                    format!("{name}  ·  {count}  ·  v2fly"),
                                    confirm(
                                        format!("{name}  ·  {count}\n{preview}\n\n{prompt}"),
                                        Action::Run(args(&["lists", "import-service", name])),
                                    ),
                                ));
                            }
                        }
                        if options.is_empty() {
                            self.message(
                                if en {
                                    "No matching services"
                                } else {
                                    "Сервисы не найдены"
                                }
                                .into(),
                                false,
                            )
                        } else {
                            self.overlay(Mode::Picker(self.prompt_title(Prompt::Service), options))
                        }
                    }
                    Err(e) => self.message(e.to_string(), true),
                }
            }
            Prompt::App => self.act(Action::Add(s.into())),
            Prompt::Route => self.act(Action::Run(args(&["explain", s]))),
            Prompt::Verify => {
                let mut a = args(&["config", "verify"]);
                for name in s.split([',', ';', ' ']).filter(|s| !s.is_empty()) {
                    a.push(name.to_lowercase())
                }
                self.act(Action::Run(a))
            }
        }
    }

    fn trial(&mut self, key: char) {
        if key == 't' {
            let target = match self.section {
                "strategies" => match self.rows().1.get(self.selected) {
                    Some((_, Action::Run(a))) if a.len() == 3 => Some(("strategy", a[2].clone())),
                    _ => None,
                },
                "proxy" => Some((
                    "tun",
                    if self.data["status"]["proxy"]["mode"] == "split" {
                        "split"
                    } else {
                        "tun"
                    }
                    .to_owned(),
                )),
                "hosts" => Some((
                    "hosts",
                    if self.data["status"]["hosts"]["applied"] == true {
                        "off"
                    } else {
                        "on"
                    }
                    .to_owned(),
                )),
                _ => None,
            };
            if let Some((kind, target)) = target {
                self.act(confirm(
                    self.t("trial.confirm").replace("{target}", &target),
                    Action::Run(args(&["trial", "start", kind, &target])),
                ))
            } else {
                self.message(self.t("trial.select"), false)
            }
        } else if let Some(id) = self.data["trial"]["active"]["id"].as_str() {
            self.act(Action::Run(args(&[
                "trial",
                if key == 'k' { "confirm" } else { "revert" },
                id,
            ])));
        } else {
            self.message(self.t("trial.none"), false)
        }
    }

    pub fn choices(&self) -> (String, Rows) {
        match &self.mode {
            Mode::Picker(title, rows) => (title.clone(), rows.clone()),
            Mode::Hosts(id, assigned) => {
                let options = items(&self.data["hosts"]["lists"])
                    .iter()
                    .map(|row| {
                        let name = string(&row["name"]);
                        let mark = if assigned.contains(name) {
                            "[x]"
                        } else {
                            "[ ]"
                        };
                        let mut next = assigned.clone();
                        if !next.remove(name) {
                            next.insert(name.into());
                        }
                        (format!("{mark} {name}"), Action::Assign(id.clone(), next))
                    })
                    .collect();
                (id.clone(), options)
            }
            _ => self.rows(),
        }
    }

    pub fn paste(&mut self, text: &str) {
        if self.closing || self.reading {
            return;
        }
        match &mut self.mode {
            Mode::Editor(name) => {
                if let Some(d) = self.drafts.get_mut(name) {
                    let text = text.replace("\r\n", "\n").replace('\r', "\n");
                    d.buffer.insert(
                        &text
                            .chars()
                            .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
                            .collect::<String>(),
                    );
                }
            }
            Mode::Prompt(_, b) => b.insert(&clean(text)),
            Mode::Console if !text.trim_end().contains(['\n', '\r']) => {
                self.console.input.insert(&clean(text.trim_end()));
                self.console.input_changed()
            }
            Mode::Console => self.message(self.t("console.invalid_input"), true),
            _ => {}
        }
    }

    fn scroll_by(&mut self, key: K, h: usize) {
        let pos = self.scroll;
        self.scroll = match key {
            K::Up | K::Char('w') => pos.saturating_sub(1),
            K::Down | K::Char('s') => pos.saturating_add(1),
            K::PageUp => pos.saturating_sub(h),
            K::PageDown => pos.saturating_add(h),
            K::Home => 0,
            K::End => usize::MAX,
            _ => return,
        };
        self.follow = key == K::End;
    }
    fn editor_key(&mut self, name: String, key: KeyEvent, h: usize) {
        if self.reading {
            return;
        }
        let ctrl = key.modifiers.contains(M::CONTROL);
        let draft = self.drafts.get_mut(&name);
        if key.code == K::F(5) {
            if draft.is_some_and(|d| d.saving) {
                return;
            }
            if self.drafts.get(&name).is_some_and(|d| d.dirty()) {
                self.act(confirm(self.t("editor.reload_confirm"), Action::Reload))
            } else {
                self.act(Action::Reload)
            }
        } else if let Some(d) = draft {
            if ctrl && key.code == K::Char('s') {
                if let Some((text, previous)) = d.save() {
                    self.enqueue(Job::ListSave(name, text, previous))
                }
                let saving = self.drafts.values().any(|d| d.saving);
                self.message(
                    self.t(if saving {
                        "editor.saving"
                    } else {
                        "editor.unchanged"
                    }),
                    false,
                );
            } else {
                d.buffer.key(key, true, h)
            }
        }
    }
    fn console_key(&mut self, key: KeyEvent, h: usize) {
        let ctrl = key.modifiers.contains(M::CONTROL);
        match key.code {
            K::Enter => {
                if self.jobs.len() >= 100 {
                    self.message(self.t("console.queue_full"), true);
                    return;
                }
                match self.console.submit(self.ctx) {
                    Ok(Some(command)) => self.enqueue(Job::Console(command)),
                    Ok(None) => {}
                    Err(e) => {
                        self.message(crate::diagnostics::mask(&self.ctx.tr(&e.to_string())), true)
                    }
                }
                self.follow = true;
            }
            K::Tab if !self.console.focus_output => {
                self.console.complete();
                self.follow = true;
            }
            K::Char('l') if ctrl => self.console.output.clear(),
            K::F(6) => self.console.focus_output = !self.console.focus_output,
            K::Char('p' | 'n') if ctrl => self.console.recall(key.code == K::Char('p')),
            K::Up | K::Down if !self.console.focus_output => self.console.recall(key.code == K::Up),
            K::PageUp | K::PageDown => self.scroll_by(key.code, h),
            _ if self.console.focus_output => self.scroll_by(key.code, h),
            _ => {
                self.console.input.key(key, false, h);
                self.console.input_changed()
            }
        }
    }
    pub fn key(&mut self, key: KeyEvent, h: usize) {
        if self.closing {
            if key.code == K::Esc {
                self.closing = false;
                self.message(self.t("console.wait_writes"), false);
            }
            return;
        }
        let ctrl = key.modifiers.contains(M::CONTROL);
        let code = key.code;
        if code == K::Esc {
            self.back();
            return;
        }
        if ctrl && code == K::Char('c') && !matches!(self.mode, Mode::Editor(_) | Mode::Confirm(..))
        {
            self.request_quit();
            return;
        }
        match &mut self.mode {
            Mode::Confirm(_, action) => {
                let a = action.clone();
                if matches!(code, K::Char('y' | 'Y' | 'д' | 'Д')) {
                    self.back();
                    self.act(*a)
                } else if matches!(code, K::Enter | K::Char('n' | 'N' | 'н' | 'Н')) {
                    self.back()
                } else {
                    self.scroll_by(code, h)
                }
                return;
            }
            Mode::Report(_, _, retry) => {
                if let Some(cmd) = retry.clone()
                    && code == K::F(5)
                {
                    self.enqueue(Job::Execute(cmd))
                } else {
                    self.scroll_by(code, h)
                }
                return;
            }
            Mode::Console => {
                self.console_key(key, h);
                return;
            }
            Mode::Editor(name) => {
                let name = name.clone();
                self.editor_key(name, key, h);
                return;
            }
            Mode::Prompt(p, b) => {
                if code == K::Enter {
                    let prompt = *p;
                    let value = std::mem::take(&mut b.text);
                    self.back();
                    self.answer(prompt, value)
                } else {
                    b.key(key, false, h)
                }
                return;
            }
            Mode::Hosts(id, names) if code == K::Enter => {
                let selected = names.iter().cloned().collect::<Vec<_>>().join(",");
                let entry = format!("{id}={selected}");
                self.back();
                self.act(Action::Run(args(&["hosts", "assign", &entry])));
                return;
            }
            _ => {}
        }
        let number = if let K::Char(c @ '1'..='9') = code {
            Some(c as usize - '1' as usize)
        } else {
            None
        };
        if matches!(self.mode, Mode::Menu) {
            if ctrl {
                if let Some(i) = number {
                    self.open(SECTIONS[i]);
                    return;
                }
                match code {
                    K::Char('e') => self.act(Action::Prompt(Prompt::Route)),
                    K::Char('f') => self.open("fix"),
                    K::Char(c @ ('t' | 'k' | 'r')) => self.trial(c),
                    _ => {}
                }
                return;
            }
            match code {
                K::Char('q') => {
                    self.request_quit();
                    return;
                }
                K::Char('?') => {
                    self.overlay(Mode::Report(
                        self.t("textual_app.help"),
                        self.t("menu.help"),
                        None,
                    ));
                    return;
                }
                K::Char(':') => {
                    self.overlay(Mode::Console);
                    self.follow = true;
                    self.message(self.t("console.ready"), false);
                    return;
                }
                K::Char('/') if matches!(self.section, "home" | "lists") => {
                    self.act(Action::Prompt(Prompt::Service));
                    return;
                }
                K::Char('/') if self.section == "strategies" => {
                    self.act(Action::Prompt(Prompt::Search));
                    return;
                }
                K::Char('x') if self.section == "strategies" => {
                    self.act(Action::Run(args(&["winws", "stop"])));
                    return;
                }
                K::Char('e') if self.section == "lists" => {
                    if let Some(name) = self.selected_list() {
                        self.act(Action::Edit(name))
                    }
                    return;
                }
                K::F(5) => {
                    self.invalidate();
                    return;
                }
                _ => {}
            }
        }
        if matches!(code, K::Left | K::Char('a')) {
            self.back();
            return;
        }
        if self.section == "logs" && matches!(self.mode, Mode::Menu) {
            if let Some(i) = number
                && i < LOGS.len()
            {
                self.log = LOGS[i];
                self.data["logs"] = Value::Null;
                self.follow = true;
                self.invalidate();
            } else {
                self.scroll_by(code, h)
            }
            return;
        }
        let (_, rows) = self.choices();
        let n = rows.len();
        if n == 0 {
            return;
        }
        self.selected = self.selected.min(n - 1);
        match code {
            K::Up | K::Char('w') => self.selected = (self.selected + n - 1) % n,
            K::Down | K::Char('s') => self.selected = (self.selected + 1) % n,
            K::PageUp => self.selected = self.selected.saturating_sub(h),
            K::PageDown => self.selected = (self.selected + h).min(n - 1),
            K::Home => self.selected = 0,
            K::End => self.selected = n - 1,
            K::Enter | K::Right | K::Char('d' | ' ' | '1'..='9') => {
                let index = number.unwrap_or(self.selected);
                let Some((_, action)) = rows.into_iter().nth(index) else {
                    return;
                };
                self.selected = index;
                if let Mode::Hosts(_, selected) = &mut self.mode
                    && let Action::Assign(_, names) = &action
                {
                    *selected = names.clone();
                    return;
                }
                if !matches!(self.mode, Mode::Menu) {
                    self.back()
                }
                self.act(action)
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn press(app: &mut App<'_>, k: K) {
        app.key(KeyEvent::new(k, M::NONE), 12)
    }
    fn control(app: &mut App<'_>, c: char) {
        app.key(KeyEvent::new(K::Char(c), M::CONTROL), 12)
    }
    #[test]
    fn idle_polls_back_off_but_trials_and_refresh_stay_responsive() {
        let ctx = Context::new(".".into());
        let mut a = App::new(&ctx);
        let sample = json!({"status":{"app":{"version":"1"}}});
        for delay in [1, 2, 4, 8, 8] {
            a.tx.send(Response::Snapshot(a.generation, Ok(sample.clone())))
                .unwrap();
            assert_eq!(a.tick(), delay == 1);
            assert_eq!(a.poll_delay, Duration::from_secs(delay));
        }
        press(&mut a, K::F(5));
        assert!(a.refresh <= Instant::now());
        assert_eq!(a.poll_delay, Duration::from_secs(1));
        for data in [
            json!({"trial":{"active":{"id":"a"}}}),
            json!({"fix":{"active":{"phase":"running"}}}),
            json!({"dns":{"trials":[{"id":"a"}]}}),
        ] {
            a.data = data;
            a.schedule_poll(false);
            assert_eq!(a.poll_delay, Duration::from_secs(1));
        }
    }

    #[test]
    fn loss_and_recovery_keep_the_visible_snapshot_and_draft() {
        let ctx = Context::new(".".into());
        let mut a = App::new(&ctx);
        let sample = json!({"lists":[{"name":"demo"}]});
        a.tx.send(Response::Snapshot(0, Ok(sample.clone())))
            .unwrap();
        assert!(a.tick());
        a.mode = Mode::Editor("demo".into());
        a.drafts.insert("demo".into(), Draft::new("base"));
        a.paste("draft ");
        for (changed, delay) in [(true, 1), (false, 2), (false, 4), (false, 4)] {
            a.tx.send(Response::Snapshot(
                0,
                Err(anyhow::anyhow!("cli.err.not_running")),
            ))
            .unwrap();
            assert_eq!(a.tick(), changed);
            assert!(!a.connected && a.error && !a.pending());
            assert_eq!(a.data, sample);
            assert_eq!(a.poll_delay, Duration::from_secs(delay));
        }
        a.tx.send(Response::Snapshot(0, Ok(sample))).unwrap();
        assert!(a.tick());
        assert!(a.connected && !a.error);
        assert_eq!(a.note, a.t("textual_app.connection_to_chimera_restored"));
        assert_eq!(a.drafts["demo"].buffer.text, "draft base");
        assert!(a.drafts["demo"].dirty());
    }

    #[test]
    fn resume_editing_while_a_save_is_in_flight() {
        let ctx = Context::new(".".into());
        let mut a = App::new(&ctx);
        a.mode = Mode::Editor("demo".into());
        a.drafts.insert("demo".into(), Draft::new("base"));
        a.paste("one ");
        control(&mut a, 's');
        press(&mut a, K::Esc);
        a.paste("two ");
        let job = a.jobs.pop_front().unwrap();
        a.finish(job, Ok(json!({})));
        assert!(matches!(a.mode, Mode::Editor(_)));
        assert_eq!(a.drafts["demo"].buffer.text, "one two base");
        assert!(a.drafts["demo"].dirty());
        assert!(!a.drafts["demo"].closing);
    }

    #[test]
    fn escape_cancels_waiting_for_exit_without_cancelling_the_write() {
        let ctx = Context::new(".".into());
        let mut a = App::new(&ctx);
        a.running = true;
        press(&mut a, K::Char('q'));
        assert!(a.closing);
        press(&mut a, K::Esc);
        assert!(a.running && !a.closing && !a.quit);
    }
    #[test]
    fn tab_in_console_does_not_run_a_command() {
        let ctx = Context::new(".".into());
        let mut a = App::new(&ctx);
        press(&mut a, K::Char(':'));
        a.paste("lists fi");
        press(&mut a, K::Tab);
        assert_eq!(a.console.input.text, "lists find ");
        assert!(!a.pending());
    }

    #[test]
    fn dialogs_require_explicit_affirmation() {
        let ctx = Context::new(".".into());
        let mut a = App::new(&ctx);
        a.connected = true;
        press(&mut a, K::Char('1'));
        press(&mut a, K::Char('6'));
        assert!(matches!(a.mode, Mode::Confirm(..)));
        press(&mut a, K::Enter);
        assert!(!a.pending());
        press(&mut a, K::Char('6'));
        press(&mut a, K::Char('y'));
        assert!(matches!(a.jobs.front(),Some(Job::Execute(cmd)) if cmd==&["panic"]));
    }
    #[test]
    fn trial_targets_and_cancelled_assignment() {
        let ctx = Context::new(".".into());
        let mut a = App::new(&ctx);
        a.connected = true;
        a.data = json!({"strategies":[{"id":"test"}],"hosts":{"providers":[{"id":"abc"}],"lists":[{"name":"a"}]}});
        press(&mut a, K::Char('2'));
        control(&mut a, 't');
        press(&mut a, K::Char('y'));
        assert!(
            matches!(a.jobs.pop_front(),Some(Job::Execute(cmd)) if cmd==["trial","start","strategy","test"])
        );
        press(&mut a, K::Esc);
        press(&mut a, K::Char('5'));
        press(&mut a, K::Char('2'));
        press(&mut a, K::Char(' '));
        press(&mut a, K::Esc);
        assert!(a.jobs.is_empty());
        press(&mut a, K::Char('2'));
        press(&mut a, K::Char(' '));
        press(&mut a, K::Enter);
        assert!(
            matches!(a.jobs.pop_front(),Some(Job::Execute(cmd)) if cmd==["hosts","assign","abc=a"])
        );
    }
    #[test]
    fn rejected_and_late_reads_never_overwrite_unsaved_input() {
        let ctx = Context::new(".".into());
        let mut a = App::new(&ctx);
        a.act(Action::Edit("demo".into()));
        let delayed = a.jobs.pop_front().unwrap();
        press(&mut a, K::Esc);
        a.act(Action::Edit("demo".into()));
        a.finish(delayed, Ok(json!({"content":"late"})));
        assert!(a.drafts.is_empty());
        let load = a.jobs.pop_front().unwrap();
        a.finish(load, Ok(json!({"content":"ok\n"})));
        a.paste("new ");
        press(&mut a, K::F(5));
        press(&mut a, K::Char('y'));
        let reload = a.jobs.pop_front().unwrap();
        a.finish(reload, Err(anyhow::anyhow!("read failed")));
        assert_eq!(a.drafts["demo"].buffer.text, "new ok\n");
        control(&mut a, 's');
        press(&mut a, K::Esc);
        let save = a.jobs.pop_front().unwrap();
        a.finish(save, Err(anyhow::anyhow!("save failed")));
        assert!(matches!(a.mode, Mode::Editor(_)));
        assert!(a.drafts["demo"].dirty());
        press(&mut a, K::Esc);
        press(&mut a, K::Char('q'));
        assert!(matches!(a.mode, Mode::Confirm(..)));
        press(&mut a, K::Char('n'));
        assert!(!a.quit);
    }
    #[test]
    fn stale_poll_and_old_route_report_are_discarded() {
        let ctx = Context::new(".".into());
        let mut a = App::new(&ctx);
        a.data = json!({"ok":1});
        a.connected = true;
        a.invalidate();
        a.refresh = Instant::now() + Duration::from_secs(60);
        a.tx.send(Response::Snapshot(0, Ok(json!({"ok":0}))))
            .unwrap();
        a.tick();
        assert_eq!(a.data["ok"], 1);
        control(&mut a, 'e');
        a.paste("example.test");
        press(&mut a, K::Enter);
        press(&mut a, K::Esc);
        let job = a.jobs.pop_front().unwrap();
        a.finish(job, Ok(Value::Null));
        assert!(matches!(a.mode, Mode::Menu));
    }

    #[test]
    fn editor_commits_only_against_original_file() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let ctx = Context::new(temp.path().to_owned());
        let lists = temp.path().join("lists");
        std::fs::create_dir(&lists)?;
        let path = lists.join("demo.txt");
        std::fs::write(&path, "# original\r\n")?;
        let baseline = Job::ListLoad("demo".into(), 1).run(&ctx)?["content"]
            .as_str()
            .unwrap()
            .to_owned();
        let save = Job::ListSave("demo".into(), "пример.рф\n".into(), baseline);
        save.run(&ctx)?;
        assert_eq!(std::fs::read_to_string(&path)?, "пример.рф\n");
        std::fs::write(&path, "external\n")?;
        assert!(save.run(&ctx).is_err());
        assert_eq!(std::fs::read_to_string(&path)?, "external\n");
        Ok(())
    }
}
