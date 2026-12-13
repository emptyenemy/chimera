//! A single reversible change per runtime. Only the owner applies or restores
//! changes. The on-disk journal always precedes the first system operation.
use crate::Context;
use anyhow::{Result, anyhow, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

static DOMAIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$").unwrap()
});

struct Request {
    kind: String,
    target: String,
    timeout: Duration,
    domains: Vec<String>,
}

fn strategy_id(s: &str) -> bool {
    !matches!(s, "" | "." | "..")
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn valid_target(kind: &str, target: &str) -> bool {
    match kind {
        "strategy" => strategy_id(target),
        "hosts" => matches!(target, "on" | "off"),
        "tun" => matches!(target, "split" | "tun"),
        _ => false,
    }
}

impl Request {
    fn parse(ctx: &Context, args: &[String]) -> Result<Self> {
        let invalid = || anyhow!(ctx.tr("err.trial.arguments"));
        let mut positional = vec![];
        let mut seconds = 60;
        let mut domains = "example.com,cloudflare.com";
        let mut words = args.iter();
        while let Some(word) = words.next() {
            if !word.starts_with("--") {
                positional.push(word);
                continue;
            }
            let (flag, value) = match word.split_once('=') {
                Some(pair) => pair,
                None => (word.as_str(), words.next().ok_or_else(invalid)?.as_str()),
            };
            match flag {
                "--seconds" => seconds = value.parse::<u64>().map_err(|_| invalid())?,
                "--domains" => domains = value,
                _ => return Err(invalid()),
            }
        }
        let &[kind, target] = positional.as_slice() else {
            return Err(invalid());
        };
        if !valid_target(kind, target) || !(15..=300).contains(&seconds) {
            return Err(invalid());
        }
        let mut names = vec![];
        for (i, domain) in domains.split(',').enumerate() {
            let name = domain.trim().to_ascii_lowercase();
            ensure!(
                i < 6 && name.len() <= 253 && DOMAIN.is_match(&name),
                ctx.tr("err.trial.domains")
            );
            if !names.contains(&name) {
                names.push(name);
            }
        }
        Ok(Self {
            kind: kind.clone(),
            target: target.clone(),
            timeout: Duration::from_secs(seconds),
            domains: names,
        })
    }
}

// Validate both new snapshots and recovery journals. A forged journal must
// never reach a backend as a free-form command or replace the system hosts.
fn valid_before(kind: &str, before: &Value) -> bool {
    let Some(fields) = before.as_object() else {
        return false;
    };
    let exact = |keys: &[&str]| {
        fields.len() == keys.len() && keys.iter().all(|&key| fields.contains_key(key))
    };
    match kind {
        "strategy" => {
            exact(&["running", "current", "last_strategy"])
                && before["running"].is_boolean()
                && (before["running"] == false || before["current"].is_string())
                && ["current", "last_strategy"].iter().all(|&key| {
                    before[key].is_null() || before[key].as_str().is_some_and(strategy_id)
                })
        }
        "tun" => {
            exact(&["running", "mode"])
                && before["running"].is_boolean()
                && matches!(before["mode"].as_str(), Some("pac" | "split" | "tun"))
        }
        // The hosts backend validates the block contents and provider data.
        "hosts" => {
            exact(&["state", "block"])
                && before["state"].is_object()
                && (before["block"].is_null() || before["block"].is_string())
        }
        _ => false,
    }
}

trait Operations {
    fn capture(&self, kind: &str, target: &str) -> Result<Value>;
    fn apply(&self, kind: &str, target: &str) -> Result<()>;
    fn restore(&self, kind: &str, before: &Value) -> Result<()>;
}

fn command(ctx: &Context, words: &[&str]) -> Result<Value> {
    let args: Vec<String> = words.iter().map(|w| w.to_string()).collect();
    // Go directly to the owning modules to avoid re-entering the trial
    // mutation guard and taking another automatic backup during rollback.
    let data = match words[0] {
        "winws" => crate::winws::run(ctx, &args)?,
        "proxy" => crate::proxy::run(ctx, &args)?,
        "hosts" => crate::hosts::run(ctx, &args)?,
        _ => unreachable!(),
    };
    ensure!(data["ok"] != false, ctx.tr("err.trial.apply"));
    Ok(data)
}

fn owned(ctx: &Context, group: &str) -> Result<Value> {
    let state = match group {
        "winws" => crate::winws::capture(ctx)?,
        "proxy" => crate::proxy::state(ctx)?,
        _ => unreachable!(),
    };
    ensure!(
        state["external"] != true && state["running"].is_boolean(),
        ctx.tr("err.trial.external")
    );
    Ok(state)
}

impl Operations for Context {
    fn capture(&self, kind: &str, target: &str) -> Result<Value> {
        ensure!(crate::is_admin(), self.tr("err.trial.admin"));
        let (section, before) = match kind {
            "strategy" => {
                let state = owned(self, "winws")?;
                let list = command(self, &["winws", "strategies"])?;
                ensure!(
                    list.as_array().is_some_and(|items| items
                        .iter()
                        .any(|s| s["id"] == target && s["runnable"] != false)),
                    self.tr("err.trial.arguments")
                );
                (
                    "winws",
                    json!({"running":state["running"],"current":state["current"],
                                "last_strategy":state["last_strategy"]}),
                )
            }
            "tun" => {
                let state = owned(self, "proxy")?;
                (
                    "proxy",
                    json!({"running":state["running"],"mode":state["mode"]}),
                )
            }
            "hosts" => ("hosts", crate::hosts::capture(self)?),
            _ => bail!(self.tr("err.trial.arguments")),
        };
        ensure!(valid_before(kind, &before), self.tr("err.trial.external"));
        crate::config::snapshot(self, &[section], &[], "auto")?;
        Ok(before)
    }

    fn apply(&self, kind: &str, target: &str) -> Result<()> {
        match kind {
            "strategy" => {
                command(self, &["winws", "start", target])?;
            }
            "tun" => {
                command(self, &["proxy", "stop"])?;
                command(self, &["proxy", "mode", target])?;
                command(self, &["proxy", "start"])?;
            }
            "hosts" => {
                command(self, &["hosts", target])?;
            }
            _ => bail!(self.tr("err.trial.arguments")),
        }
        Ok(())
    }

    fn restore(&self, kind: &str, before: &Value) -> Result<()> {
        ensure!(crate::is_admin(), self.tr("err.trial.admin"));
        ensure!(
            valid_before(kind, before),
            self.tr("err.trial.invalid_record")
        );
        match kind {
            "strategy" => {
                owned(self, "winws")?;
                command(self, &["winws", "stop"])?;
                if before["running"] == true {
                    command(
                        self,
                        &["winws", "start", before["current"].as_str().unwrap()],
                    )?;
                }
                crate::winws::set_last_strategy(self, before["last_strategy"].as_str())?;
            }
            "tun" => {
                owned(self, "proxy")?;
                command(self, &["proxy", "stop"])?;
                command(self, &["proxy", "mode", before["mode"].as_str().unwrap()])?;
                if before["running"] == true {
                    command(self, &["proxy", "start"])?;
                }
            }
            "hosts" => crate::hosts::restore(self, before)?,
            _ => unreachable!(),
        }
        Ok(())
    }
}

#[derive(Default)]
struct Session {
    path: PathBuf,
    active: Value,
    last: Value,
    deadline: Option<Instant>,
    // Dropping the sender wakes the timer immediately on confirm, panic or revert.
    timer: Option<mpsc::Sender<()>>,
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

// A snapshot can include provider data and a hosts block. Restrict its ACL
// before publishing the name, including when the owner is a Windows service.
const MAX_JOURNAL: u64 = 16 << 20;

fn save(path: &Path, record: &Value) -> Result<()> {
    let parent = path.parent().ok_or_else(|| anyhow!("trial.json"))?;
    fs::create_dir_all(parent)?;
    let mut tmp = crate::ipc::private_file(parent)?;
    serde_json::to_writer(&mut tmp, record)?;
    ensure!(tmp.as_file().metadata()?.len() <= MAX_JOURNAL, "trial.json");
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    #[cfg(unix)]
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn read(path: &Path) -> io::Result<Value> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    if path.is_symlink() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > MAX_JOURNAL {
        return Err(io::ErrorKind::InvalidData.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions.
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    let mut raw = Vec::new();
    file.take(MAX_JOURNAL + 1).read_to_end(&mut raw)?;
    Ok(serde_json::from_slice(&raw)?)
}

impl Session {
    fn load(path: PathBuf) -> Self {
        let mut session = Self {
            path,
            ..Self::default()
        };
        let record = match read(&session.path) {
            Ok(record) => record,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return session,
            Err(_) => Value::Null,
        };
        let kind = record["kind"].as_str().unwrap_or_default();
        let id = record["id"].as_str().unwrap_or_default();
        if record["schema"].as_u64() == Some(1)
            && id.len() == 16
            && id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && valid_target(kind, record["target"].as_str().unwrap_or_default())
            && valid_before(kind, &record["before"])
        {
            if record["phase"] != "cancelled" {
                session.active = json!({"schema":1,"id":id,"kind":kind,"target":record["target"],
                    "before":record["before"],"phase":"interrupted","checks":[],"checks_done":false});
            }
        } else {
            session.active = json!({"phase":"invalid","checks":[],"checks_done":false,
                                    "error":"err.trial.invalid_record"});
        }
        session
    }

    fn public(&self) -> Value {
        if self.active.is_null() {
            return Value::Null;
        }
        let mut data = json!({});
        for key in [
            "id",
            "kind",
            "target",
            "phase",
            "checks",
            "checks_done",
            "reason",
            "error",
        ] {
            data[key] = self.active[key].clone();
        }
        data["seconds_left"] = json!(self.deadline.map_or(0, |t| {
            t.saturating_duration_since(Instant::now())
                .as_secs_f64()
                .ceil() as u64
        }));
        data
    }

    fn state(&self) -> Value {
        json!({"active":self.public(), "last":self.last})
    }

    fn start(&mut self, ctx: &Context, ops: &impl Operations, request: &Request) -> Result<String> {
        ensure!(self.active.is_null(), ctx.tr("err.trial.busy"));
        let before = ops.capture(&request.kind, &request.target)?;
        let id = format!("{:016x}", rand::random::<u64>());
        let record = json!({"schema":1,"id":id,"kind":request.kind,"target":request.target,
                        "before":before,"phase":"applying","checks":[],"checks_done":false});
        save(&self.path, &record).map_err(|_| anyhow!(ctx.tr("err.trial.save")))?;
        self.active = record;
        let applied = ops.apply(&request.kind, &request.target).and_then(|_| {
            self.active["phase"] = json!("pending");
            self.deadline = Some(Instant::now() + request.timeout);
            save(&self.path, &self.active)
        });
        if applied.is_err() {
            self.revert(ops, "apply_failed");
            bail!(ctx.tr("err.trial.apply"));
        }
        Ok(id)
    }

    fn finish(&mut self, phase: &str, reason: Option<&str>) {
        self.timer = None;
        self.deadline = None;
        self.active["phase"] = json!(phase);
        self.active["reason"] = json!(reason);
        self.active["error"] = Value::Null;
        self.last = self.public();
        self.active = Value::Null;
    }

    fn revert(&mut self, ops: &impl Operations, reason: &str) {
        self.timer = None;
        self.deadline = None;
        let Some(kind) = self.active["kind"].as_str() else {
            return;
        };
        if ops.restore(kind, &self.active["before"]).is_err() || remove(&self.path).is_err() {
            // Keep the original journal intact so the user can retry.
            self.active["phase"] = json!("rollback_failed");
            self.active["reason"] = json!(reason);
            self.active["error"] = json!("err.trial.rollback");
        } else {
            self.finish("reverted", Some(reason));
        }
    }

    fn abandon(&mut self, ctx: &Context) -> Result<()> {
        if self.active.is_null() {
            return Ok(());
        }
        self.active["phase"] = json!("cancelled");
        let saved = save(&self.path, &self.active).is_ok();
        self.finish("cancelled", Some("panic"));
        ensure!(
            remove(&self.path).is_ok() || saved,
            ctx.tr("err.trial.save")
        );
        Ok(())
    }

    fn confirm(&mut self, ctx: &Context, ops: &impl Operations) -> Result<()> {
        if self.deadline.is_some_and(|t| t <= Instant::now()) {
            self.revert(ops, "timeout");
            bail!(ctx.tr("err.trial.expired"));
        }
        ensure!(
            self.active["phase"] == "pending",
            ctx.tr("err.trial.expired")
        );
        ensure!(
            self.active["checks_done"] == true,
            ctx.tr("err.trial.checking")
        );
        remove(&self.path).map_err(|_| anyhow!(ctx.tr("err.trial.save")))?;
        self.finish("confirmed", None);
        Ok(())
    }

    fn checked(&mut self, ops: &impl Operations, id: &str, checks: Vec<Value>) {
        if self.active["id"] != id || self.active["phase"] != "pending" {
            return;
        }
        let failed = checks
            .iter()
            .any(|c| !matches!(c["status"].as_str(), Some("ok" | "challenge")));
        self.active["checks"] = Value::Array(checks);
        self.active["checks_done"] = json!(true);
        if self.deadline.is_some_and(|t| t <= Instant::now()) {
            self.revert(ops, "timeout");
        } else if failed {
            self.revert(ops, "check_failed");
        }
    }

    fn expire(&mut self, ops: &impl Operations, id: &str) {
        if self.active["id"] == id && self.active["phase"] == "pending" {
            self.revert(ops, "timeout");
        }
    }
}

type Shared = Arc<Mutex<Session>>;
static SESSIONS: LazyLock<Mutex<HashMap<PathBuf, Shared>>> = LazyLock::new(Mutex::default);

fn session(ctx: &Context) -> Shared {
    let mut sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    sessions
        .entry(ctx.data.clone())
        .or_insert_with(|| Arc::new(Mutex::new(Session::load(ctx.data.join("trial.json")))))
        .clone()
}

fn schedule(
    deadline: Instant,
    expire: impl FnOnce() + Send + 'static,
) -> io::Result<mpsc::Sender<()>> {
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("trial-timeout".into())
        .spawn(move || {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if let Err(mpsc::RecvTimeoutError::Timeout) = receiver.recv_timeout(remaining) {
                expire();
            }
        })?;
    Ok(sender)
}

fn check_sites(domains: &[String], check: impl Fn(&str) -> Result<Value> + Sync) -> Vec<Value> {
    thread::scope(|scope| {
        let handles: Vec<_> = domains
            .iter()
            .map(|name| thread::Builder::new().spawn_scoped(scope, || check(name)))
            .collect();
        handles
            .into_iter()
            .zip(domains)
            .map(|(handle, name)| {
                let result = handle
                    .ok()
                    .and_then(|h| h.join().ok())
                    .and_then(Result::ok)
                    .unwrap_or_default();
                json!({"domain":name, "status":result["status"].as_str().unwrap_or("error"),
                   "ms":result["ms"].as_u64()})
            })
            .collect()
    })
}

fn arm(
    ctx: &Context,
    shared: &Shared,
    state: &mut Session,
    id: String,
    domains: Vec<String>,
) -> io::Result<()> {
    let owner = ctx.clone();
    let timer = Arc::clone(shared);
    let ticket = id.clone();
    state.timer = Some(schedule(state.deadline.unwrap(), move || {
        let _lock = crate::mutation_lock().lock();
        timer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .expire(&owner, &ticket);
    })?);
    let owner = ctx.clone();
    let worker = Arc::clone(shared);
    thread::Builder::new()
        .name("trial-checks".into())
        .spawn(move || {
            // Never hold the owner lock across network checks. The timer may
            // restore the settings while a resolver or remote host is stalled.
            let results = check_sites(&domains, |name| crate::check::reach(&owner, name));
            let _lock = crate::mutation_lock().lock();
            worker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .checked(&owner, &id, results);
        })?;
    Ok(())
}

pub fn busy(ctx: &Context) -> bool {
    !session(ctx).try_lock().is_ok_and(|s| s.active.is_null())
}

pub fn guard(ctx: &Context, args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("trial" | "panic") => return Ok(()),
        Some("config") if args.get(1).is_some_and(|a| a == "restore") => {
            let handle = session(ctx);
            if let Ok(s) = handle.try_lock()
                && matches!(
                    s.active["phase"].as_str(),
                    Some("invalid" | "interrupted" | "rollback_failed")
                )
            {
                return Ok(());
            }
        }
        _ => {}
    }
    ensure!(!busy(ctx), ctx.tr("err.trial.busy"));
    Ok(())
}

pub fn abandon(ctx: &Context) -> Result<()> {
    session(ctx)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .abandon(ctx)
}

/// Called by the persistent module owner on startup and before shutdown.
pub fn recover(ctx: &Context) -> Result<()> {
    let _lock = crate::mutation_lock().lock();
    let handle = session(ctx);
    let mut s = handle.lock().unwrap_or_else(|e| e.into_inner());
    if !s.active.is_null() {
        ensure!(
            s.active["phase"] != "invalid",
            ctx.tr("err.trial.invalid_record")
        );
        s.revert(ctx, "interrupted");
        ensure!(s.active.is_null(), ctx.tr("err.trial.rollback"));
    }
    Ok(())
}

pub fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    let handle = session(ctx);
    let mut s = handle.lock().unwrap_or_else(|e| e.into_inner());
    match args.get(1).map(String::as_str) {
        Some("state") if args.len() == 2 => {}
        Some("start") => {
            let request = Request::parse(ctx, &args[2..])?;
            ensure!(
                !crate::host::starting() && !crate::host::closing(),
                ctx.tr("err.trial.owner")
            );
            let id = s.start(ctx, ctx, &request)?;
            if arm(ctx, &handle, &mut s, id, request.domains).is_err() {
                s.revert(ctx, "apply_failed");
                bail!(ctx.tr("err.trial.apply"));
            }
        }
        Some(action @ ("confirm" | "revert")) if args.len() == 3 => {
            ensure!(s.active["id"] == args[2], ctx.tr("err.trial.not_found"));
            if action == "confirm" {
                s.confirm(ctx, ctx)?;
            } else {
                s.revert(ctx, "cancelled");
            }
        }
        _ => bail!(ctx.tr("err.trial.arguments")),
    }
    Ok(s.state())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use tempfile::{TempDir, tempdir};

    #[derive(Default)]
    struct Fake {
        applied: Cell<bool>,
        restored: Cell<usize>,
        fail_apply: Cell<bool>,
        fail_restore: Cell<bool>,
    }

    impl Operations for Fake {
        fn capture(&self, _: &str, _: &str) -> Result<Value> {
            Ok(json!({"state":{"private":"saved"},"block":null}))
        }
        fn apply(&self, _: &str, _: &str) -> Result<()> {
            self.applied.set(true);
            ensure!(!self.fail_apply.get(), "private diagnostic");
            Ok(())
        }
        fn restore(&self, kind: &str, before: &Value) -> Result<()> {
            assert_eq!(kind, "hosts");
            assert_eq!(before["state"]["private"], "saved");
            self.restored.set(self.restored.get() + 1);
            ensure!(!self.fail_restore.get(), "private diagnostic");
            self.applied.set(false);
            Ok(())
        }
    }

    fn args(words: &str) -> Vec<String> {
        words.split_whitespace().map(str::to_string).collect()
    }

    fn setup() -> (TempDir, Context, Session, Fake, Request) {
        let temp = tempdir().unwrap();
        let ctx = Context::new(temp.path().to_owned());
        let s = Session::load(ctx.data.join("trial.json"));
        let request = Request::parse(&ctx, &args("hosts on")).unwrap();
        (temp, ctx, s, Fake::default(), request)
    }

    #[test]
    fn timer_expires_without_a_client_and_cancellation_wakes_it() {
        let (tx, rx) = mpsc::channel();
        let _running = schedule(Instant::now(), move || tx.send(()).unwrap()).unwrap();
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let (tx, rx) = mpsc::channel();
        let timer = schedule(Instant::now() + Duration::from_secs(300), move || {
            tx.send(()).unwrap()
        })
        .unwrap();
        drop(timer);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn control_sites_are_reported_in_order_with_only_public_fields() {
        let sites = args("a.com b.com c.com");
        let results = check_sites(&sites, |name| match name {
            "a.com" => Ok(json!({"status":"ok","ms":12,"private":"saved"})),
            "b.com" => bail!("private diagnostic"),
            _ => Ok(json!({"status":"challenge"})),
        });
        assert_eq!(
            results,
            vec![
                json!({"domain":"a.com","status":"ok","ms":12}),
                json!({"domain":"b.com","status":"error","ms":null}),
                json!({"domain":"c.com","status":"challenge","ms":null})
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn refuses_redirected_or_world_writable_journals() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let (_temp, ctx, mut s, ops, request) = setup();
        s.start(&ctx, &ops, &request).unwrap();
        let link = ctx.data.join("test-link");
        symlink(&s.path, &link).unwrap();
        assert_eq!(Session::load(link).active["phase"], "invalid");
        let mode = fs::metadata(&s.path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
        fs::set_permissions(&s.path, fs::Permissions::from_mode(0o666)).unwrap();
        assert_eq!(Session::load(s.path).active["phase"], "invalid");
    }

    #[test]
    fn only_valid_targets_times_and_control_domains() {
        let (_temp, ctx, _, _, _) = setup();
        for bad in [
            "tun pac",
            "hosts enable",
            "strategy ../id",
            "strategy a --seconds 14",
            "strategy a --seconds=301",
            "strategy a --seconds -1",
            "hosts on --domains=",
            "hosts on --domains a.com,a.com,a.com,a.com,a.com,a.com,a.com",
            "hosts on --domains a.com,",
            "hosts on --domains https://a.com",
            "hosts on --domains a.com/path",
            "hosts on --domains a.com:443",
            "hosts on --domains 127.0.0.1",
            "hosts on --domains a-.com",
            "hosts on --seconds",
        ] {
            assert!(Request::parse(&ctx, &args(bad)).is_err(), "{bad}");
        }
        let valid = Request::parse(
            &ctx,
            &args("--seconds=15 tun split --domains EXAMPLE.COM,example.com,b.co"),
        )
        .unwrap();
        assert_eq!(valid.domains, ["example.com", "b.co"]);
        assert_eq!(valid.timeout.as_secs(), 15);
        assert!(Request::parse(&ctx, &args("strategy my-alt --seconds 300")).is_ok());
    }

    #[test]
    fn snapshot_validation_rejects_malformed_and_unsafe_records() {
        let mut original = json!({"running":true, "current":"abc", "last_strategy":null});
        assert!(valid_before("strategy", &original));
        original["current"] = Value::Null;
        assert!(!valid_before("strategy", &original));
        original["current"] = json!("../bad");
        assert!(!valid_before("strategy", &original));
        assert!(valid_before("tun", &json!({"running":false, "mode":"pac"})));
        assert!(!valid_before(
            "tun",
            &json!({"running":"false", "mode":"pac"})
        ));
        assert!(!valid_before(
            "tun",
            &json!({"running":false, "mode":"other"})
        ));
        assert!(!valid_before(
            "hosts",
            &json!({"state":{}, "block":null, "extra":"!"})
        ));
    }

    #[test]
    fn confirmed_trial_ignores_stale_timers_and_never_exposes_snapshot() {
        let (_temp, ctx, mut s, ops, request) = setup();
        let id = s.start(&ctx, &ops, &request).unwrap();
        assert!(s.confirm(&ctx, &ops).is_err());
        assert!(!s.state().to_string().contains("private"));
        assert!(s.public()["seconds_left"].as_u64().unwrap() > 0);
        s.checked(
            &ops,
            &id,
            vec![json!({"status":"ok"}), json!({"status":"challenge"})],
        );
        s.confirm(&ctx, &ops).unwrap();
        s.expire(&ops, &id);
        assert_eq!(s.last["phase"], "confirmed");
        assert!(!s.state().to_string().contains("private"));
        assert!(s.active.is_null() && ops.applied.get() && !s.path.exists());
        assert_eq!(ops.restored.get(), 0);
    }

    #[test]
    fn cannot_confirm_at_deadline_even_if_timer_is_late() {
        let (_temp, ctx, mut s, ops, request) = setup();
        let id = s.start(&ctx, &ops, &request).unwrap();
        s.checked(&ops, &id, vec![json!({"status":"ok"})]);
        s.deadline = Some(Instant::now());
        assert!(s.confirm(&ctx, &ops).is_err());
        assert_eq!(s.last["reason"], "timeout");
        assert!(!ops.applied.get());
    }

    #[test]
    fn expired_trial_cannot_clobber_new_trial() {
        let (_temp, ctx, mut s, ops, request) = setup();
        let first = s.start(&ctx, &ops, &request).unwrap();
        let before = fs::read(&s.path).unwrap();
        assert!(s.start(&ctx, &ops, &request).is_err());
        assert_eq!(before, fs::read(&s.path).unwrap());
        s.expire(&ops, &first);
        assert_eq!(s.last["reason"], "timeout");
        assert!(!ops.applied.get());
        let second = s.start(&ctx, &ops, &request).unwrap();
        s.checked(&ops, &first, vec![json!({"status":"error"})]);
        s.expire(&ops, &first);
        assert_eq!(s.active["id"], second);
        assert_eq!(ops.restored.get(), 1);
    }

    #[test]
    fn failed_checks_rollback_and_report_the_failure() {
        let (_temp, ctx, mut s, ops, request) = setup();
        for status in ["blocked", "dns_error", "error", "http_error"] {
            let id = s.start(&ctx, &ops, &request).unwrap();
            s.checked(
                &ops,
                &id,
                vec![json!({"status":"ok"}), json!({"status":status})],
            );
            assert_eq!(s.last["reason"], "check_failed");
            assert_eq!(s.last["checks"][1]["status"], status);
            assert!(!ops.applied.get());
        }
    }

    #[test]
    fn interrupted_apply_and_corrupt_journal() {
        let (_temp, ctx, mut s, ops, request) = setup();
        s.start(&ctx, &ops, &request).unwrap();
        let mut recovered = Session::load(s.path.clone());
        assert_eq!(recovered.active["phase"], "interrupted");
        assert!(recovered.confirm(&ctx, &ops).is_err());
        recovered.revert(&ops, "interrupted");
        assert!(!ops.applied.get() && !s.path.exists());
        fs::write(&s.path, "invalid").unwrap();
        let mut invalid = Session::load(s.path);
        assert_eq!(invalid.active["phase"], "invalid");
        assert!(invalid.start(&ctx, &ops, &request).is_err());
        assert!(!ops.applied.get());
        assert!(busy(&ctx));
        assert!(guard(&ctx, &args("proxy stop")).is_err());
        assert!(guard(&ctx, &args("config restore 123")).is_ok());
        assert!(guard(&ctx, &args("panic")).is_ok());
        abandon(&ctx).unwrap();
        assert!(!busy(&ctx));
    }

    #[test]
    fn stale_client_cannot_revert_another_trial() {
        let (_temp, ctx, mut s, ops, request) = setup();
        let id = s.start(&ctx, &ops, &request).unwrap();
        let state = run(&ctx, &args("trial state")).unwrap();
        assert_eq!(state["active"]["id"], id);
        assert_eq!(state["active"]["phase"], "interrupted");
        assert!(!state.to_string().contains("private"));
        let before = fs::read(&s.path).unwrap();
        for action in ["confirm", "revert"] {
            assert!(run(&ctx, &args(&format!("trial {action} stale"))).is_err());
        }
        assert!(run(&ctx, &args(&format!("trial confirm {id}"))).is_err());
        assert_eq!(fs::read(&s.path).unwrap(), before);
        assert!(guard(&ctx, &args("config restore 123")).is_ok());
        assert!(guard(&ctx, &args("hosts on")).is_err());
        assert!(guard(&ctx, &args("trial revert stale")).is_ok());
        abandon(&ctx).unwrap();
        assert!(guard(&ctx, &args("hosts on")).is_ok());
    }

    #[test]
    fn panic_cancels_pending_restore() {
        let (_temp, ctx, mut s, ops, request) = setup();
        let id = s.start(&ctx, &ops, &request).unwrap();
        s.abandon(&ctx).unwrap();
        s.expire(&ops, &id);
        s.checked(&ops, &id, vec![json!({"status":"error"})]);
        assert_eq!(s.last["reason"], "panic");
        assert_eq!(ops.restored.get(), 0);
        assert!(Session::load(s.path).active.is_null());
    }

    #[test]
    fn apply_failure_is_rolled_back_and_sanitized() {
        let (_temp, ctx, mut s, ops, request) = setup();
        ops.fail_apply.set(true);
        assert!(
            !s.start(&ctx, &ops, &request)
                .unwrap_err()
                .to_string()
                .contains("private")
        );
        assert_eq!(s.last["reason"], "apply_failed");
        assert!(!ops.applied.get() && !s.path.exists());
    }

    #[test]
    fn failed_rollback_retains_snapshot_for_retry() {
        let (_temp, ctx, mut s, ops, request) = setup();
        s.start(&ctx, &ops, &request).unwrap();
        ops.fail_restore.set(true);
        s.revert(&ops, "cancelled");
        assert!(s.path.exists() && ops.applied.get());
        assert_eq!(s.active["phase"], "rollback_failed");
        assert!(!s.state().to_string().contains("private"));
        assert!(s.start(&ctx, &ops, &request).is_err());
        ops.fail_restore.set(false);
        s.revert(&ops, "cancelled");
        assert_eq!(s.last["phase"], "reverted");
        assert!(s.last["error"].is_null());
        assert!(!ops.applied.get() && !s.path.exists());
    }

    #[test]
    fn no_change_before_journal_was_persisted() {
        let (_temp, ctx, mut s, ops, request) = setup();
        fs::create_dir_all(&s.path).unwrap();
        assert!(s.start(&ctx, &ops, &request).is_err());
        assert!(!ops.applied.get());
        assert!(s.active.is_null());
    }
}
