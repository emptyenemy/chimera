//! Automatic diagnosis and reversible tuning. Only the module owner runs the
//! search. All module changes and rollback share the application mutation lock;
//! probes and progress polling never hold it.
mod engine;
mod memory;
mod ops;
mod render;
pub use render::render;

use crate::{Context, config, mutation_lock, trial};
use anyhow::{Result, bail, ensure};
use engine::{Plan, STEPS, Service};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime};

fn now() -> f64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn rows(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn select(ctx: &Context, mut services: Vec<Service>, requested: &[String]) -> Result<Vec<Service>> {
    if requested.is_empty() {
        return Ok(services);
    }
    let mut result = vec![];
    for name in requested {
        if result.iter().any(|s: &Service| &s.name == name) {
            continue;
        }
        let Some(i) = services.iter().position(|s| &s.name == name) else {
            bail!(
                ctx.tr("err.autotune.unknown_service")
                    .replace("{name}", name)
            );
        };
        result.push(services.swap_remove(i));
    }
    Ok(result)
}

fn parse(ctx: &Context, args: &[String], settings: &Value) -> Result<(Plan, Vec<String>)> {
    let mut plan = Plan {
        exclude: settings["autotune_exclude"].clone(),
        ..Plan::default()
    };
    let mut names = vec![];
    let mut args = args.iter();
    let mut only = None;
    let mut skip = vec![];
    let invalid = || anyhow::anyhow!(ctx.tr("err.autotune.arguments"));
    while let Some(arg) = args.next() {
        if arg == "--test-strategies" {
            plan.benchmark = true;
            continue;
        }
        if arg == "--smart" {
            plan.smart = true;
            continue;
        }
        if !arg.starts_with("--") {
            names.push(arg.clone());
            continue;
        }
        let (key, value) = match arg.split_once('=') {
            Some(pair) => pair,
            None => (arg.as_str(), args.next().ok_or_else(invalid)?.as_str()),
        };
        let values = value
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        for &v in &values {
            ensure!(
                STEPS.contains(&v),
                ctx.tr("cli.fix.unknown_step")
                    .replace("{step}", v)
                    .replace("{steps}", &STEPS.join(", "))
            );
        }
        match key {
            "--only" => only = Some(values),
            "--skip" => skip = values,
            _ => return Err(invalid()),
        }
    }
    if plan.benchmark {
        ensure!(
            only.is_none() && skip.is_empty() && names.len() == 1,
            invalid()
        );
        plan.steps = vec!["strategy"];
        return Ok((plan, names));
    }
    let chosen = match only {
        Some(steps) => steps,
        None if !skip.is_empty() || settings["autotune_steps"].is_null() => STEPS.to_vec(),
        None => rows(&settings["autotune_steps"])
            .iter()
            .map(|s| s.as_str().ok_or_else(invalid))
            .collect::<Result<Vec<_>>>()?,
    };
    ensure!(chosen.iter().all(|s| STEPS.contains(s)), invalid());
    plan.steps = STEPS
        .into_iter()
        .filter(|s| chosen.contains(s) && !skip.contains(s))
        .collect();
    ensure!(!plan.steps.is_empty(), ctx.tr("cli.fix.no_steps"));
    Ok((plan, names))
}

const PUBLIC: &[&str] = &[
    "id",
    "phase",
    "mode",
    "trigger",
    "services",
    "steps",
    "stage",
    "current",
    "log",
    "report",
    "error",
    "reason",
    "started",
    "finished",
    "cancelling",
];

fn public(record: &Value) -> Value {
    if record.is_null() {
        return Value::Null;
    }
    let mut obj = json!({});
    for &k in PUBLIC {
        obj[k] = record[k].clone();
    }
    obj
}

fn path(ctx: &Context) -> PathBuf {
    ctx.data.join("autotune.json")
}

#[derive(Default)]
struct Journal {
    active: Value,
    last: Value,
}
type Handle = Arc<Mutex<Journal>>;

fn journal(ctx: &Context) -> Handle {
    static JOURNALS: LazyLock<Mutex<HashMap<PathBuf, Handle>>> = LazyLock::new(Default::default);
    JOURNALS
        .lock()
        .entry(path(ctx))
        .or_insert_with(|| Arc::new(Mutex::new(Journal::load(ctx))))
        .clone()
}

impl Journal {
    fn load(ctx: &Context) -> Self {
        if !path(ctx).try_exists().unwrap_or(true) {
            return Self::default();
        }
        let mut active = if path(ctx).is_symlink() {
            Value::Null
        } else {
            crate::read_json(&path(ctx), Value::Null).unwrap_or_default()
        };
        let valid = active["schema"] == 1
            && active["id"]
                .as_str()
                .is_some_and(|s| s.len() == 16 && s.bytes().all(|c| c.is_ascii_hexdigit()))
            && active["before"].is_object()
            && matches!(
                active["phase"].as_str(),
                Some("running" | "done" | "rollback_failed")
            )
            && (active.get("touched").is_none()
                || active["touched"].as_array().is_some_and(|v| {
                    v.iter()
                        .all(|s| s.as_str().is_some_and(|s| STEPS.contains(&s)))
                }));
        if !valid || !ops::valid_snapshot(&active) {
            active = json!({"phase":"invalid","error":"err.autotune.invalid_record"});
        } else if active["phase"] == "running" {
            active["phase"] = json!("interrupted");
        }
        Self {
            active,
            last: Value::Null,
        }
    }

    fn state(&self) -> Value {
        json!({"active":public(&self.active),"last":public(&self.last)})
    }

    fn blocked(&self) -> bool {
        !self.active.is_null() && self.active["phase"] != "done"
    }

    fn close(&mut self, ctx: &Context, phase: &str, reason: Option<&str>) -> Result<()> {
        match fs::remove_file(path(ctx)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => (),
        }
        self.last = public(&self.active);
        self.last["provider"] = self.active["provider"].clone();
        self.last["phase"] = json!(phase);
        self.last["reason"] = json!(reason);
        self.last["finished"] = json!(now());
        for k in ["cancelling", "stage", "current"] {
            self.last[k] = Value::Null;
        }
        self.active = Value::Null;
        Ok(())
    }

    fn rollback(&mut self, ctx: &Context, phase: &str) -> Result<()> {
        self.rollback_with(ctx, phase, |step, before| ops::restore(ctx, step, before))
    }

    fn rollback_with(
        &mut self,
        ctx: &Context,
        phase: &str,
        mut restore: impl FnMut(&str, &Value) -> Result<()>,
    ) -> Result<()> {
        // Old journals predate the touched set. They contain all four snapshots.
        let mut failed = vec![];
        for step in ["dns", "proxy", "hosts", "strategy"] {
            if self
                .active
                .get("touched")
                .is_some_and(|t| !rows(t).iter().any(|v| v == step))
            {
                continue;
            }
            if restore(step, &self.active["before"]).is_err() {
                failed.push(step);
            }
        }
        if failed.is_empty() && self.close(ctx, phase, None).is_ok() {
            return Ok(());
        }
        self.active["phase"] = json!("rollback_failed");
        self.active["error"] = json!("err.autotune.rollback");
        self.active["stage"] = Value::Null;
        self.active["current"] = Value::Null;
        self.active["touched"] = json!(failed);
        save(ctx, &self.active)?;
        bail!(ctx.tr("err.autotune.rollback"))
    }
}

fn save(ctx: &Context, record: &Value) -> Result<()> {
    fs::create_dir_all(&ctx.data)?;
    let mut tmp = crate::ipc::private_file(&ctx.data)?;
    serde_json::to_writer(&mut tmp, record)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path(ctx)).map_err(|e| e.error)?;
    #[cfg(unix)]
    if let Ok(dir) = fs::File::open(&ctx.data) {
        dir.sync_all()?
    }
    Ok(())
}

/// The caller controls whether network-based location detection is enabled.
pub fn provider_country(ctx: &Context) -> Option<String> {
    let key = memory::key(&crate::dns::adapters().ok()?);
    memory::provider(ctx, key.as_deref())["country"]
        .as_str()
        .map(str::to_owned)
}

pub fn active(ctx: &Context) -> bool {
    !journal(ctx).lock().active.is_null()
}

pub fn blocks_changes(ctx: &Context) -> bool {
    journal(ctx).lock().blocked()
}

pub fn guard(ctx: &Context, args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("panic" | "fix") => return Ok(()),
        Some("config")
            if args.get(1).is_some_and(|s| s == "restore")
                && matches!(
                    journal(ctx).lock().active["phase"].as_str(),
                    Some("invalid" | "interrupted" | "rollback_failed")
                ) =>
        {
            return Ok(());
        }
        _ => (),
    }
    ensure!(!blocks_changes(ctx), ctx.tr("err.autotune.busy"));
    Ok(())
}

pub fn abandon(ctx: &Context) -> Result<()> {
    let _guard = mutation_lock().lock();
    let handle = journal(ctx);
    let mut j = handle.lock();
    if !j.active.is_null() {
        j.close(ctx, "cancelled", Some("panic"))?;
    }
    Ok(())
}

pub fn recover(ctx: &Context) -> Result<()> {
    let _guard = mutation_lock().lock();
    let handle = journal(ctx);
    let mut j = handle.lock();
    match j.active["phase"].as_str() {
        Some("invalid") => bail!(ctx.tr("err.autotune.invalid_record")),
        Some("running" | "interrupted") => j.rollback(ctx, "interrupted"),
        _ => Ok(()),
    }
}

struct Session<'a> {
    ctx: &'a Context,
    handle: Handle,
    id: String,
    before: Value,
    hosts_before: Value,
}

impl Session<'_> {
    fn live(&self) -> Result<()> {
        let j = self.handle.lock();
        ensure!(
            j.active["id"] == self.id
                && j.active["phase"] == "running"
                && j.active["cancelling"] != true
                && !crate::host::closing(),
            "cancelled"
        );
        Ok(())
    }

    fn change(&self, apply: impl FnOnce() -> Result<()>) -> Result<()> {
        let _guard = mutation_lock().lock();
        self.live()?;
        apply()
    }

    fn touch(&self, step: &str) -> Result<()> {
        let _guard = mutation_lock().lock();
        self.live()?;
        let mut j = self.handle.lock();
        if !rows(&j.active["touched"]).iter().any(|v| v == step) {
            j.active["touched"]
                .as_array_mut()
                .expect("new journal")
                .push(json!(step));
            save(self.ctx, &j.active)?;
        }
        Ok(())
    }

    fn event(&self, mut event: Value) -> Result<()> {
        let mut j = self.handle.lock();
        ensure!(
            j.active["id"] == self.id && j.active["cancelling"] != true && !crate::host::closing(),
            "cancelled"
        );
        let rec = &mut j.active;
        match event["type"].as_str() {
            Some("phase") => {
                rec["stage"] = event["phase"].clone();
                rec["current"] = Value::Null;
            }
            Some("candidate") => {
                event.as_object_mut().expect("event object").remove("type");
                rec["current"] = event;
            }
            _ => {
                let log = rec["log"].as_array_mut().expect("new journal");
                if log.len() >= 60 {
                    log.remove(0);
                }
                log.push(event);
            }
        }
        Ok(())
    }

    fn finish(&self, result: Result<Value>, key: Option<&str>, provider: Value) -> Result<Value> {
        let _guard = mutation_lock().lock();
        let mut j = self.handle.lock();
        if j.active["id"] != self.id {
            return Ok(j.state());
        }
        if j.active["cancelling"] == true || crate::host::closing() {
            j.rollback(self.ctx, "cancelled")?;
        } else if let Ok(report) = result {
            let mut done = j.active.clone();
            done["phase"] = json!("done");
            done["stage"] = Value::Null;
            done["current"] = Value::Null;
            done["finished"] = json!(now());
            done["provider"] = provider.clone();
            if report["benchmark"] == true {
                // Successful tests already restored the baseline. A later revert
                // must never undo a change made after the measurement.
                done["touched"] = json!([]);
                done["before"] = json!({});
            }
            done["report"] = report;
            if save(self.ctx, &done).is_err() {
                j.active["error"] = json!("err.autotune.save");
                j.rollback(self.ctx, "failed")?;
            } else {
                let _ = memory::remember(self.ctx, key, &done["report"]["fixes"], &provider);
                j.active = done;
            }
        } else {
            // The error may contain a command or URL. Don't put raw errors in
            // the public session, which is read by clients with no secret access.
            j.active["error"] = json!("autotune_failed");
            j.rollback(self.ctx, "failed")?;
        }
        Ok(j.state())
    }
}

fn begin<'a>(
    ctx: &'a Context,
    services: &[Service],
    plan: &Plan,
    watch: bool,
) -> Result<Session<'a>> {
    let _guard = mutation_lock().lock();
    ensure!(!crate::host::closing(), ctx.tr("err.autotune.owner"));
    ensure!(crate::is_admin(), ctx.tr("err.autotune.admin"));
    ensure!(
        !trial::busy(ctx) && crate::dns::trials(ctx)?.is_empty(),
        ctx.tr("err.trial.busy")
    );
    let handle = journal(ctx);
    let j = handle.lock();
    ensure!(
        !j.blocked() && (!watch || j.active.is_null()),
        ctx.tr("err.autotune.busy")
    );
    drop(j);
    let before = ops::capture(ctx, &plan.steps)?;
    config::snapshot(ctx, &["winws", "proxy", "hosts"], &[], "auto")?;
    let id = format!("{:016x}", rand::random::<u64>());
    let names = services.iter().map(|s| &s.name).collect::<Vec<_>>();
    let rec = json!({"schema":1,"id":id,"phase":"running","mode":if plan.smart{"smart"}else{"fast"},
            "trigger":if watch{"watch"}else{"user"},"services":names,"steps":plan.steps,"exclude":plan.exclude,
            "before":before,"touched":[],"started":now(),"log":[],"stage":"diagnose"});
    save(ctx, &rec).map_err(|_| anyhow::anyhow!(ctx.tr("err.autotune.save")))?;
    let mut j = handle.lock();
    if !j.active.is_null() {
        j.last = public(&j.active);
        j.last["provider"] = j.active["provider"].clone();
        j.last["phase"] = json!("kept");
    }
    j.active = rec;
    drop(j);
    Ok(Session {
        ctx,
        handle,
        id,
        before,
        hosts_before: Value::Null,
    })
}

fn search(mut session: Session<'_>, services: Vec<Service>, mut plan: Plan) -> Result<Value> {
    let ctx = session.ctx;
    let mut key = None;
    let mut provider = Value::Null;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        session.live()?;
        if plan.benchmark {
            return engine::tune(&mut session, &services, &plan);
        }
        key = memory::key(&crate::dns::adapters().unwrap_or_default());
        (provider, plan.hints) = memory::hints(ctx, key.as_deref());
        plan.memory = memory::network(ctx, key.as_deref())["services"].clone();
        engine::tune(&mut session, &services, &plan)
    }))
    .unwrap_or_else(|_| Err(anyhow::anyhow!("worker failed")));
    session.finish(result, key.as_deref(), provider)
}

fn start(ctx: &Context, services: Vec<Service>, plan: Plan, watch: bool) -> Result<Value> {
    let session = begin(ctx, &services, &plan, watch)?;
    search(session, services, plan)
}

/// The protocol 1 API returns the initial state immediately. CLI calls use
/// the same state machine synchronously, avoiding a race with stale results.
pub fn start_background(ctx: &Context, args: &[String]) -> Result<Value> {
    ensure!(
        matches!(args,[group,action,..] if group=="fix" && action=="run"),
        ctx.tr("err.autotune.arguments")
    );
    let (plan, names) = parse(ctx, &args[2..], &config::load(ctx)?)?;
    let services = select(ctx, ops::catalog(ctx)?, &names)?;
    let _guard = mutation_lock().lock();
    let session = begin(ctx, &services, &plan, false)?;
    let initial = session.handle.lock().state();
    let owner = ctx.clone();
    let Session {
        id, handle, before, ..
    } = session;
    let worker = std::thread::Builder::new()
        .name("chimera-autotune".into())
        .spawn(move || {
            let session = Session {
                ctx: &owner,
                id,
                handle,
                before,
                hosts_before: Value::Null,
            };
            // Failure is recorded in the journal and available via fix status.
            let _ = search(session, services, plan);
        });
    if let Err(error) = worker {
        journal(ctx).lock().close(ctx, "failed", None)?;
        return Err(error.into());
    }
    Ok(initial)
}

pub fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    let action = args.get(1).map(String::as_str).unwrap_or("run");
    let rest = args.get(2..).unwrap_or_default();
    ensure!(
        rest.is_empty() || matches!(action, "run" | "check"),
        ctx.tr("err.autotune.arguments")
    );
    match action {
        "services" => Ok(json!(ops::catalog(ctx)?)),
        "methods" => ops::methods(ctx),
        "check" => engine::diagnose(ctx, &select(ctx, ops::catalog(ctx)?, rest)?),
        "run" => {
            let (plan, names) = parse(ctx, rest, &config::load(ctx)?)?;
            let services = select(ctx, ops::catalog(ctx)?, &names)?;
            start(ctx, services, plan, false)
        }
        "status" => Ok(journal(ctx).lock().state()),
        "cancel" => {
            let h = journal(ctx);
            let mut j = h.lock();
            ensure!(
                j.active["phase"] == "running",
                ctx.tr("err.autotune.not_running")
            );
            j.active["cancelling"] = json!(true);
            Ok(j.state())
        }
        "keep" | "revert" => {
            let _guard = mutation_lock().lock();
            let h = journal(ctx);
            let mut j = h.lock();
            if action == "keep" {
                ensure!(
                    j.active["phase"] == "done",
                    ctx.tr("err.autotune.nothing_to_keep")
                );
                j.close(ctx, "kept", None)?;
            } else {
                ensure!(
                    matches!(
                        j.active["phase"].as_str(),
                        Some("done" | "interrupted" | "rollback_failed")
                    ),
                    ctx.tr("err.autotune.nothing_to_revert")
                );
                j.rollback(ctx, "reverted")?;
            }
            Ok(j.state())
        }
        "report" => {
            let h = journal(ctx);
            let j = h.lock();
            let rec = if j.active["report"].is_object() {
                &j.active
            } else {
                &j.last
            }
            .clone();
            drop(j);
            memory::report(ctx, &rec)
        }
        _ => bail!(ctx.tr("err.autotune.arguments")),
    }
}

pub struct Watch {
    next: Instant,
    failed: BTreeSet<String>,
    key: Option<String>,
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            next: Instant::now() + Duration::from_secs(120),
            failed: BTreeSet::new(),
            key: None,
        }
    }
}

impl Watch {
    fn due(&mut self, key: String, result: &Value) -> Vec<String> {
        let failed: BTreeSet<_> = rows(&result["services"])
            .iter()
            .filter(|s| s["ok"] == false && result["offline"] != true)
            .filter_map(|s| s["name"].as_str().map(str::to_owned))
            .collect();
        if self.key.as_ref() != Some(&key) {
            self.failed.clear();
        }
        self.key = Some(key);
        let due = self
            .failed
            .intersection(&failed)
            .cloned()
            .collect::<Vec<_>>();
        self.failed = failed;
        due
    }

    /// Called by the owner's maintenance worker. An unconfirmed result, an
    /// active trial or a change of network must not trigger a new search.
    pub fn poll(&mut self, ctx: &Context) -> Result<()> {
        if Instant::now() < self.next {
            return Ok(());
        }
        self.next = Instant::now() + Duration::from_secs(900);
        let config = config::load(ctx)?;
        if config["autotune_watch"] != true
            || active(ctx)
            || trial::busy(ctx)
            || !crate::dns::trials(ctx)?.is_empty()
        {
            self.failed.clear();
            return Ok(());
        }
        let Some(key) = memory::key(&crate::dns::adapters()?) else {
            self.failed.clear();
            return Ok(());
        };
        let remembered = memory::network(ctx, Some(&key));
        let services = ops::catalog(ctx)?
            .into_iter()
            .filter(|s| remembered["services"][&s.name]["id"].is_string())
            .collect::<Vec<_>>();
        if services.is_empty() {
            self.failed.clear();
            return Ok(());
        }
        let result = engine::diagnose(ctx, &services)?;
        let due = self.due(key.clone(), &result);
        if due.is_empty() {
            return Ok(());
        }
        let config = config::load(ctx)?;
        if config["autotune_watch"] == true
            && !crate::host::closing()
            && memory::key(&crate::dns::adapters()?).as_ref() == Some(&key)
        {
            let (plan, _) = parse(ctx, &[], &config)?;
            start(ctx, select(ctx, services, &due)?, plan, true)?;
            self.failed.clear();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
