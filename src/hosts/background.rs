//! Polling is owned by the resident runtime. Network probes happen outside
//! the mutation lock, and their results are discarded if the bindings changed.
use super::{Context, Result, Value, ensure, json, load, lock, write_json};
use anyhow::Context as _;
use std::collections::BTreeMap;
use std::io::Write;
use std::time::Instant;

fn defaults() -> Value {
    json!({"refresh_enabled":true,"refresh_interval":21600,"check_enabled":true,"check_interval":900,
        "autoswitch_enabled":false,"provider_order":[]})
}

fn valid(key: &str, value: &Value) -> bool {
    match key {
        "refresh_enabled" | "check_enabled" | "autoswitch_enabled" => value.is_boolean(),
        "check_interval" | "refresh_interval" => value.as_u64().is_some_and(|n| n > 0),
        "provider_order" => value
            .as_array()
            .is_some_and(|list| list.iter().all(|v| v.as_str().is_some_and(super::valid_id))),
        _ => false,
    }
}

pub(super) fn options(old: &Value) -> Value {
    let mut result = defaults();
    for (key, value) in result.as_object_mut().unwrap() {
        if valid(key, &old[key]) {
            *value = old[key].clone();
        }
    }
    result
}

pub(super) fn updated(ctx: &Context, old: &Value, patch: &Value) -> Result<Value> {
    let mut result = options(old);
    for (key, value) in patch
        .as_object()
        .with_context(|| ctx.tr("err.hosts.manager.background_options_must_be_object"))?
    {
        if result.get(key).is_none() {
            continue;
        }
        ensure!(
            valid(key, value),
            "{}",
            ctx.tr("err.hosts.manager.invalid_background_option")
                .replace("{p0}", key)
        );
        result[key] = value.clone();
    }
    Ok(result)
}

pub(super) fn configure(ctx: &Context, params: &[String]) -> Result<Value> {
    if params.is_empty() {
        return Ok(options(&load(ctx)?["background"]));
    }
    let _guard = lock(ctx)?;
    let mut saved = load(ctx)?;
    let mut patch = json!({});
    for arg in params {
        let (key, value) = arg.split_once('=').context("hosts background key=value")?;
        patch[key.trim()] = serde_json::from_str(value).unwrap_or_else(|_| json!(value));
    }
    saved["background"] = updated(ctx, &saved["background"], &patch)?;
    write_json(&ctx.data.join("hosts.json"), &saved)?;
    Ok(saved["background"].take())
}

pub(super) fn allowed(ctx: &Context) -> bool {
    !crate::host::closing() && !crate::trial::busy(ctx) && !crate::fix::blocks_changes(ctx)
}

fn log(ctx: &Context, message: &str) {
    let logs = ctx.data.join("logs");
    let _ = std::fs::create_dir_all(&logs);
    let path = logs.join("hosts.log");
    if logs.is_symlink() || path.is_symlink() {
        return;
    }
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1024 * 1024) {
        let _ = std::fs::rename(&path, logs.join("hosts.log.1"));
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
    {
        let _ = writeln!(
            file,
            "{} {}",
            jiff::ZonedDateTime::now().strftime("%F %T"),
            message.replace(['\n', '\r'], " ")
        );
    }
}

fn sample(entries: &[Value], probe: impl Fn(&str) -> bool + Sync) -> Value {
    let mut by_provider: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let mut total = 0;
    for batch in entries.chunks(32) {
        if crate::host::closing() {
            break;
        }
        std::thread::scope(|s| {
            let workers: Vec<_> = batch
                .iter()
                .map(|e| {
                    let host = e["host"].as_str().filter(|h| super::valid_host(h));
                    let probe = &probe;
                    s.spawn(move || host.is_some_and(probe))
                })
                .collect();
            for (record, job) in batch.iter().zip(workers) {
                let key = record["provider"].as_str().unwrap_or_default();
                let (alive, count) = by_provider.entry(key).or_default();
                *count += 1;
                if job.join().unwrap_or(false) {
                    *alive += 1;
                    total += 1;
                }
            }
        });
    }
    let mut providers = json!({});
    for (id, (alive, n)) in by_provider {
        providers[id] = json!({"alive":alive,"total":n,"ratio":alive as f64/n as f64});
    }
    json!({"providers":providers,"alive":total,"total":entries.len(),
        "ratio":(!entries.is_empty()).then(||total as f64/entries.len() as f64),
        "checked_at":jiff::Timestamp::now().as_second()})
}

fn switch(ctx: &Context, saved: &mut Value, from: &str, to: &str, health: &Value) -> Result<()> {
    let assignments = saved["assignments"]
        .as_object_mut()
        .context("Invalid hosts assignments")?;
    let previous = assignments.remove(from).context("Missing hosts provider")?;
    let destination = assignments
        .entry(to.to_owned())
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .context("Not a DNS provider")?;
    for name in previous.as_array().context("Not a DNS provider")? {
        if !destination.contains(name) {
            destination.push(name.clone());
        }
    }
    let reason = ctx
        .tr("msg.modules.hosts.background.degraded_alive")
        .replace("{p0}", &health["alive"].to_string())
        .replace("{p1}", &health["total"].to_string());
    let event =
        json!({"from":from,"to":to,"when":jiff::Timestamp::now().as_second(),"reason":reason});
    let mut events = saved["switch_log"].as_array().cloned().unwrap_or_default();
    events.push(event.clone());
    events.drain(..events.len().saturating_sub(20));
    saved["switch_log"] = json!(events);
    saved["last_switch"] = event;
    Ok(())
}

pub struct Background {
    started: Instant,
    checked: Option<Instant>,
    refreshed: Instant,
    sources: Option<Instant>,
    streak: BTreeMap<String, usize>,
    bindings: Value,
}
impl Default for Background {
    fn default() -> Self {
        let started = Instant::now();
        Self {
            started,
            checked: None,
            refreshed: started,
            sources: None,
            streak: BTreeMap::new(),
            bindings: Value::Null,
        }
    }
}

impl Background {
    pub fn poll(&mut self, ctx: &Context) -> Result<()> {
        if !allowed(ctx) {
            return Ok(());
        }
        let saved = load(ctx)?;
        if saved["enabled"] != true
            || saved["assignments"]
                .as_object()
                .is_none_or(|m| m.is_empty())
        {
            self.streak.clear();
            return Ok(());
        }
        let now = Instant::now();
        let opts = options(&saved["background"]);
        if self.sources.map_or_else(
            || self.started.elapsed().as_secs() >= 60,
            |last| last.elapsed().as_secs() >= 86400,
        ) {
            self.sources = Some(now);
            for src in super::sources::providers(ctx)? {
                let Some(id) = src["id"].as_str() else {
                    continue;
                };
                if super::active(&saved["assignments"][id])
                    && allowed(ctx)
                    && let Err(e) = super::sources::refresh(ctx, id, src["auto"] == true, true)
                {
                    log(ctx, &format!("{id}: {e}"));
                }
            }
        }
        if allowed(ctx)
            && opts["refresh_enabled"] == true
            && self.refreshed.elapsed().as_secs() >= opts["refresh_interval"].as_u64().unwrap()
        {
            self.refreshed = now;
            if let Err(e) = refresh(ctx, &saved) {
                log(ctx, &e.to_string());
            }
        }
        let due = self.checked.map_or_else(
            || self.started.elapsed().as_secs() >= 60,
            |last| last.elapsed().as_secs() >= opts["check_interval"].as_u64().unwrap(),
        );
        if due && opts["check_enabled"] == true && allowed(ctx) {
            self.checked = Some(now);
            self.check(ctx)?;
        }
        Ok(())
    }

    fn check(&mut self, ctx: &Context) -> Result<()> {
        let mut saved = load(ctx)?;
        let entries = saved["entries"]
            .as_array()
            .context("Invalid hosts entries")?;
        let opts = options(&saved["background"]);
        if saved["enabled"] != true || entries.is_empty() || opts["check_enabled"] != true {
            return Ok(());
        }
        let health = sample(entries, |host| {
            allowed(ctx) && crate::check::local(ctx, host, None).is_ok_and(|v| v["status"] == "ok")
        });
        {
            let _mutation = crate::mutation_lock().lock();
            let _guard = lock(ctx)?;
            if !allowed(ctx) || saved != load(ctx)? {
                return Ok(());
            }
            saved["health"] = health.clone();
            write_json(&ctx.data.join("hosts.json"), &saved)?;
        }
        if saved["assignments"] != self.bindings || opts["autoswitch_enabled"] != true {
            self.streak.clear();
            self.bindings = saved["assignments"].clone();
        }
        if opts["autoswitch_enabled"] != true {
            return Ok(());
        }
        let providers = super::available(ctx)?;
        let dns = |id: &str| {
            providers
                .iter()
                .any(|p| p["type"] == "dns" && p["id"] == id)
        };
        let order: Vec<&str> = opts["provider_order"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .filter(|id| dns(id))
            .collect();
        for (id, item) in health["providers"].as_object().unwrap() {
            if !dns(id) || !saved["assignments"][id].is_array() {
                continue;
            }
            let streak = self.streak.entry(id.clone()).or_default();
            if item["ratio"].as_f64().unwrap_or_default() >= 0.5 {
                *streak = 0;
                continue;
            }
            *streak += 1;
            if *streak < 2 {
                continue;
            }
            let skip = order.iter().position(|v| v == id).map_or(0, |i| i + 1);
            let mut candidates = order.iter().cycle().skip(skip).take(order.len()).copied();
            let Some(to) = candidates.find(|&v| {
                v != id && allowed(ctx) && super::ping(ctx, v).is_ok_and(|r| r["ok"] == true)
            }) else {
                continue;
            };
            let _mutation = crate::mutation_lock().lock();
            let _guard = lock(ctx)?;
            if !allowed(ctx) || saved != load(ctx)? {
                return Ok(());
            }
            switch(ctx, &mut saved, id, to, item)?;
            super::sync_locked(ctx, saved)?;
            *streak = 0;
            log(ctx, &format!("{id} -> {to}"));
            break;
        }
        Ok(())
    }
}

fn refresh(ctx: &Context, saved: &Value) -> Result<()> {
    if !saved["assignments"]
        .as_object()
        .is_some_and(|m| m.values().any(Value::is_array))
    {
        return Ok(());
    }
    let old = super::file::read(ctx)?;
    let (block, entries) = super::prepare(ctx, saved, super::file::newline(&old))?;
    // A transient timeout for a subset of names is not an IP change.
    if let Some(previous) = saved["entries"].as_array() {
        let known = previous
            .iter()
            .map(|v| (&v["host"], &v["provider"], &v["ip"]))
            .collect::<std::collections::HashSet<_>>();
        if entries
            .iter()
            .all(|v| known.contains(&(&v["host"], &v["provider"], &v["ip"])))
        {
            return Ok(());
        }
    }
    let _mutation = crate::mutation_lock().lock();
    let _guard = lock(ctx)?;
    if !allowed(ctx) || saved != &load(ctx)? {
        return Ok(());
    }
    let mut next = saved.clone();
    next["entries"] = Value::Array(entries);
    next["health"] = Value::Null;
    super::file::commit(ctx, &old, block.as_deref(), &next)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn options_are_validated_on_write_and_defaulted_on_read() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let ctx = Context::new(temp.path().into());
        assert_eq!(options(&json!({"check_interval":0}))["check_interval"], 900);
        configure(
            &ctx,
            &[
                "check_interval=60".into(),
                "provider_order=[\"a\",\"b\"]".into(),
            ],
        )?;
        assert!(configure(&ctx, &["check_interval=0".into()]).is_err());
        assert_eq!(configure(&ctx, &[])?["check_interval"], 60);
        let mut worker = Background::default();
        worker.poll(&ctx)?;
        Ok(())
    }

    #[test]
    fn health_totals_and_switch_preserve_existing_lists() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let ctx = Context::new(temp.path().into());
        let health = sample(
            &[
                json!({"host":"foo","provider":"a"}),
                json!({"host":"bar","provider":"b"}),
            ],
            |h| h == "foo",
        );
        assert_eq!(health["ratio"], 0.5);
        assert_eq!(health["providers"]["a"]["ratio"], 1.0);
        let mut saved = json!({"assignments":{"a":["foo","bar"],"b":["bar","baz"]}});
        switch(&ctx, &mut saved, "b", "a", &health["providers"]["b"])?;
        assert_eq!(saved["assignments"], json!({"a":["foo","bar","baz"]}));
        Ok(())
    }
}
