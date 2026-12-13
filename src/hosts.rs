//! Hosts bindings, DNS resolution and reversible updates of the managed section.
mod background;
mod file;
mod render;
pub use render::render;
pub mod resolver;
pub mod sources;

use crate::{Context, lists, providers, read_json, write_json};
use anyhow::{Context as _, Result, bail, ensure};
pub use background::Background;
pub use file::hosts_path;
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::net::IpAddr;
use std::time::Duration;

fn lock(ctx: &Context) -> Result<File> {
    std::fs::create_dir_all(&ctx.data)?;
    let path = ctx.data.join(".hosts.lock");
    ensure!(!path.is_symlink(), "Invalid hosts lock file");
    let guard = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    guard.lock()?;
    Ok(guard)
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && !matches!(id, "." | "..")
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}

fn valid_host(host: &str) -> bool {
    let bytes = host.as_bytes();
    (1..=253).contains(&bytes.len())
        && (bytes[0].is_ascii_alphanumeric() || bytes[0] == b'_')
        && (bytes.len() == 1 || bytes[bytes.len() - 1].is_ascii_alphanumeric())
        && bytes
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}

fn require_admin(_ctx: &Context) -> Result<()> {
    #[cfg(not(test))]
    ensure!(crate::is_admin(), "{}", _ctx.tr("err.admin.hosts"));
    Ok(())
}

fn active(value: &Value) -> bool {
    value == true || value.as_array().is_some_and(|a| !a.is_empty())
}

fn load(ctx: &Context) -> Result<Value> {
    let file = ctx.data.join("hosts.json");
    let file = if ctx.data == ctx.root.join("data") && !file.try_exists()? {
        ctx.root.join("modules/hosts/state.json")
    } else {
        file
    };
    let mut saved = read_json(&file, json!({}))?;
    let fields = saved.as_object_mut().context("Invalid hosts.json")?;
    fields.entry("enabled").or_insert(json!(true));
    fields.entry("assignments").or_insert(json!({}));
    fields.entry("entries").or_insert(json!([]));
    ensure!(
        saved["assignments"].is_object()
            && saved["entries"].is_array()
            && saved["enabled"].is_boolean(),
        "Invalid hosts.json"
    );
    Ok(saved)
}

pub fn assignments(ctx: &Context) -> Result<Value> {
    Ok(load(ctx)?["assignments"].take())
}

fn summarize(saved: &Value, applied: bool) -> Value {
    json!({"applied":applied,"enabled":saved["enabled"],"assignments":saved["assignments"],
           "count":saved["entries"].as_array().map_or(0,Vec::len),"health":saved["health"],
           "last_switch":saved["last_switch"],"background":background::options(&saved["background"])})
}

pub fn state(ctx: &Context) -> Result<Value> {
    Ok(summarize(
        &load(ctx)?,
        file::block(&file::read(ctx)?)?.is_some(),
    ))
}

fn available(ctx: &Context) -> Result<Vec<Value>> {
    let mut result = providers::load_all(ctx)?;
    result.retain_mut(|p| {
        if p["unblock"] != true {
            return false;
        }
        p["type"] = json!("dns");
        true
    });
    result.extend(sources::providers(ctx)?);
    Ok(result)
}

fn overview(ctx: &Context) -> Result<Value> {
    let hidden = providers::hidden_ids(ctx)?;
    let mut providers = available(ctx)?;
    providers.retain(|p| {
        p["builtin"] != true || !p["id"].as_str().is_some_and(|id| hidden.contains(id))
    });
    for p in &mut providers {
        providers::redact(ctx, p);
    }
    let lists = lists::run_offline(ctx, &["lists".into(), "show".into()])?;
    Ok(json!({"providers":providers,"lists":lists,"state":state(ctx)?}))
}

fn servers(provider: &Value) -> Vec<String> {
    ["servers", "ipv6"]
        .iter()
        .filter_map(|k| provider[k].as_array())
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_owned))
        .collect()
}

fn ping(ctx: &Context, id: &str) -> Result<Value> {
    if let Some(p) = sources::providers(ctx)?.into_iter().find(|p| p["id"] == id) {
        let records = sources::entries(ctx, id);
        let mut result = json!({"id":id,"name":p["name"],"ok":records.as_ref().is_ok_and(|v|!v.is_empty()),"ip":null,"ms":null});
        if let Err(e) = records {
            result["reason"] = json!(e.to_string());
        }
        return Ok(result);
    }
    let p = providers::get(ctx, id)?;
    let (ips, ms) = resolver::timed_resolve(
        "chatgpt.com",
        p["doh"].as_str(),
        &servers(&p),
        Duration::from_secs(2),
    );
    Ok(
        json!({"id":id,"name":p["name"],"ok":!ips.is_empty(),"ms":(!ips.is_empty()).then_some(ms),"ip":ips.first()}),
    )
}

fn resolve_domains(domains: &[String], provider: &Value) -> Result<Vec<(String, String)>> {
    let servers = servers(provider);
    let doh = provider["doh"].as_str();
    let mut output = vec![];
    for batch in domains.chunks(8) {
        ensure!(!crate::host::closing(), "Hosts lookup interrupted");
        std::thread::scope(|s| -> Result<()> {
            let jobs: Vec<_> = batch
                .iter()
                .filter(|h| valid_host(h))
                .map(|h| {
                    let servers = &servers;
                    s.spawn(move || {
                        resolver::resolve(h, doh, servers, Duration::from_secs(6))
                            .into_iter()
                            .next()
                            .map(|ip| (ip, h.clone()))
                    })
                })
                .collect();
            for job in jobs {
                output.extend(
                    job.join()
                        .map_err(|_| anyhow::anyhow!("Hosts resolver failed"))?,
                );
            }
            Ok(())
        })?;
    }
    Ok(output)
}

fn validate_assignments(ctx: &Context, map: &Value) -> Result<()> {
    for (id, value) in map.as_object().context("Invalid hosts assignments")? {
        ensure!(valid_id(id), "Invalid hosts provider id");
        if value != true {
            for name in value.as_array().context("Invalid hosts binding")? {
                lists::path(ctx, name.as_str().context("Invalid hosts list")?)?;
            }
        }
    }
    Ok(())
}

fn prepare(ctx: &Context, saved: &Value, nl: &str) -> Result<(Option<String>, Vec<Value>)> {
    let plan = saved["assignments"]
        .as_object()
        .context("Invalid hosts bindings")?;
    if saved["enabled"] != true || !plan.values().any(active) {
        return Ok((None, vec![]));
    }
    require_admin(ctx)?;
    validate_assignments(ctx, &saved["assignments"])?;
    let direct = read_json(&ctx.data.join("proxy.json"), json!({}))?["direct_lists"].take();
    let direct = if direct.is_null() {
        vec![]
    } else {
        lists::split_lists(ctx, &serde_json::from_value::<Vec<String>>(direct)?)?.0
    };
    let providers = available(ctx)?;
    let mut lines = vec![file::BEGIN.to_owned()];
    let mut entries = vec![];
    let mut unavailable = vec![];
    let mut skipped = false;
    let mut attempted = false;
    for (id, bound) in plan.iter().filter(|(_, v)| active(v)) {
        let p = providers
            .iter()
            .find(|p| p["id"] == id.as_str())
            .with_context(|| {
                ctx.tr("err.dns_providers.dns_provider_was_not_found")
                    .replace("{p0}", id)
            })?;
        let name = p["name"].as_str().context("Missing hosts provider name")?;
        ensure!(
            !name.chars().any(char::is_control),
            "Invalid hosts provider name"
        );
        let records = if p["type"] == "static" {
            match sources::entries(ctx, id) {
                Ok(records) => records,
                Err(err)
                    if err
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
                {
                    unavailable.push(err.to_string());
                    continue;
                }
                Err(err) => return Err(err),
            }
        } else {
            let names = serde_json::from_value::<Vec<String>>(bound.clone())?;
            let mut hosts = lists::split_lists(ctx, &names)?.0;
            hosts.retain(|h| {
                let excluded = lists::covered_by(h, &direct);
                skipped |= excluded;
                !excluded
            });
            attempted |= !hosts.is_empty();
            resolve_domains(&hosts, p)?
        };
        let mut first = true;
        for (ip, host) in records {
            if lists::covered_by(&host, &direct) {
                skipped = true;
                continue;
            }
            if first {
                lines.push(format!("# {name}"));
                first = false;
            }
            lines.push(format!("{ip} {host}"));
            entries.push(json!({"host":host,"ip":ip,"provider":id}));
        }
    }
    if entries.is_empty() {
        ensure!(unavailable.is_empty(), "{}", unavailable.join("\n"));
        // If every bound name moved to "always direct", stale mappings must disappear.
        if skipped && !attempted {
            return Ok((None, vec![]));
        }
        bail!(ctx.tr("err.hosts.manager.no_addresses_resolved_are_the_providers_unavaila"));
    }
    lines.push(file::END.into());
    lines.push(String::new());
    let text = lines.join(nl);
    file::validate(&text)?;
    Ok((Some(text), entries))
}

fn sync_locked(ctx: &Context, mut saved: Value) -> Result<Value> {
    let old = file::read(ctx)?;
    let (block, entries) = prepare(ctx, &saved, file::newline(&old))?;
    if saved["entries"].as_array() != Some(&entries) {
        saved["health"] = Value::Null;
    }
    saved["entries"] = Value::Array(entries);
    file::commit(ctx, &old, block.as_deref(), &saved)?;
    Ok(summarize(&saved, block.is_some()))
}

pub fn resync(ctx: &Context) -> Result<Value> {
    let _guard = lock(ctx)?;
    sync_locked(ctx, load(ctx)?)
}

pub fn provider_changed(ctx: &Context, id: &str) -> Result<Value> {
    let _guard = lock(ctx)?;
    let mut saved = load(ctx)?;
    if saved["assignments"].get(id).is_none() {
        return state(ctx);
    }
    if !available(ctx)?.iter().any(|p| p["id"] == id) {
        saved["assignments"]
            .as_object_mut()
            .context("Invalid hosts bindings")?
            .remove(id);
    }
    sync_locked(ctx, saved)
}

fn patch(ctx: &Context, saved: &mut Value, settings: &Value) -> Result<()> {
    ensure!(settings.is_object(), "Invalid hosts configuration");
    if let Some(enabled) = settings.get("enabled") {
        ensure!(enabled.is_boolean(), "Invalid hosts enabled flag");
        saved["enabled"] = enabled.clone();
    }
    if let Some(assignments) = settings.get("assignments") {
        validate_assignments(ctx, assignments)?;
        saved["assignments"] = assignments.clone();
        saved["assignments"]
            .as_object_mut()
            .unwrap()
            .retain(|_, v| active(v));
    }
    if let Some(opts) = settings.get("background") {
        saved["background"] = background::updated(ctx, &saved["background"], opts)?;
    }
    Ok(())
}

/// Restore settings from a backup. Rebuild records using current providers.
pub fn restore_config(ctx: &Context, config: &Value) -> Result<Value> {
    let _guard = lock(ctx)?;
    let mut saved = load(ctx)?;
    patch(ctx, &mut saved, config)?;
    sync_locked(ctx, saved)
}

pub fn capture(ctx: &Context) -> Result<Value> {
    let _guard = lock(ctx)?;
    let bytes = file::read(ctx)?;
    let block = file::block(&bytes)?;
    if let Some(raw) = block {
        file::validate(raw)?;
    }
    Ok(json!({"state":load(ctx)?,"block":block}))
}

/// Roll back a trial without another network lookup or replacing unrelated edits.
pub fn restore(ctx: &Context, before: &Value) -> Result<()> {
    let _guard = lock(ctx)?;
    let invalid = || ctx.tr("err.trial.invalid_record");
    ensure!(
        before.as_object().is_some_and(|m| m.len() == 2) && before["state"].is_object(),
        "{}",
        invalid()
    );
    let mut validated = json!({});
    patch(ctx, &mut validated, &before["state"])?;
    if let Some(entries) = before["state"].get("entries") {
        for entry in entries.as_array().with_context(invalid)? {
            ensure!(
                entry["host"].as_str().is_some_and(valid_host)
                    && entry["ip"]
                        .as_str()
                        .is_some_and(|ip| ip.parse::<IpAddr>().is_ok()),
                "{}",
                invalid()
            );
        }
    }
    let block = match before.get("block") {
        Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            file::validate(raw)?;
            Some(raw.as_str())
        }
        _ => bail!(invalid()),
    };
    file::commit(ctx, &file::read(ctx)?, block, &before["state"])
}

fn assign(ctx: &Context, params: &[String]) -> Result<Value> {
    let _guard = lock(ctx)?;
    let mut saved = load(ctx)?;
    let mut map = if params.iter().any(|s| s == "--replace") {
        json!({})
    } else {
        saved["assignments"].clone()
    };
    let sources = sources::providers(ctx)?;
    for item in params.iter().filter(|s| *s != "--replace") {
        let (id, lists) = item
            .split_once('=')
            .filter(|(id, _)| valid_id(id.trim()))
            .with_context(|| ctx.tr("cli.usage.need_assign").replace("{item}", "…"))?;
        let id = id.trim();
        let names = lists
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        let is_static = sources.iter().any(|s| s["id"] == id);
        if names.is_empty() || (is_static && matches!(names.as_slice(), ["off" | "false" | "0"])) {
            map.as_object_mut().unwrap().remove(id);
        } else {
            map[id] = if is_static { json!(true) } else { json!(names) };
        }
    }
    validate_assignments(ctx, &map)?;
    saved["assignments"] = map;
    sync_locked(ctx, saved)
}

pub fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    let [group, action, rest @ ..] = args else {
        bail!("hosts --help")
    };
    ensure!(group == "hosts", "hosts --help");
    match (action.as_str(), rest) {
        ("state", []) => state(ctx),
        ("overview", []) => overview(ctx),
        ("on" | "off", []) => {
            require_admin(ctx)?;
            restore_config(ctx, &json!({"enabled":action=="on"}))
        }
        ("assign", params) => assign(ctx, params),
        ("provider-add" | "provider-delete", _) => providers::run(ctx, args),
        ("ping", [id]) => ping(ctx, id),
        ("source-add", [name, url]) => sources::add(ctx, name, url),
        ("source-check", [id]) => sources::refresh(ctx, id, false, false),
        ("source-update", [id]) => sources::refresh(ctx, id, true, false),
        ("source-auto", [id, flag]) => {
            let value = match flag.trim().to_lowercase().as_str() {
                "on" | "true" | "yes" | "да" | "1" => true,
                "off" | "false" | "no" | "нет" | "0" => false,
                _ => bail!(ctx.tr("cli.usage.need_onoff")),
            };
            sources::set_auto(ctx, id, value)
        }
        ("background", opts) => background::configure(ctx, opts),
        _ => bail!("hosts --help"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    fn execute(ctx: &Context, args: &[&str]) -> Result<Value> {
        run(
            ctx,
            &std::iter::once("hosts".to_owned())
                .chain(args.iter().map(|s| s.to_string()))
                .collect::<Vec<_>>(),
        )
    }
    #[test]
    fn disabled_assignments_and_static_roundtrip() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let ctx = Context::new(tmp.path().into());
        let path = ctx.root.join("test-hosts");
        let original = b"# user\r\n127.0.0.1 localhost\r\n";
        fs::write(&path, original)?;
        crate::atomic_write(
            &ctx.root.join("strategies/hosts/flowseal.txt"),
            b"1.2.3.4 foo.example\n::1 b.example\n",
        )?;
        assert_eq!(state(&ctx)?["applied"], false);
        execute(&ctx, &["off"])?;
        execute(&ctx, &["assign", "flowseal-hosts=on"])?;
        assert_eq!(fs::read(&path)?, original);
        assert_eq!(execute(&ctx, &["on"])?["count"], 2);
        let before = capture(&ctx)?;
        let applied = fs::read(&path)?;
        assert!(execute(&ctx, &["assign", "--replace", "unknown=x"]).is_err());
        assert_eq!(before, capture(&ctx)?);
        execute(&ctx, &["assign", "flowseal-hosts="])?;
        assert_eq!(fs::read(&path)?, original);
        restore(&ctx, &before)?;
        assert_eq!(fs::read(&path)?, applied);
        crate::atomic_write(&ctx.root.join("lists/direct.txt"), b"example\n")?;
        write_json(
            &ctx.data.join("proxy.json"),
            &json!({"direct_lists":["direct"]}),
        )?;
        assert_eq!(resync(&ctx)?["count"], 0);
        assert_eq!(fs::read(&path)?, original);
        Ok(())
    }
    #[test]
    fn unavailable_bundle_does_not_disable_an_independent_source() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let ctx = Context::new(tmp.path().into());
        fs::write(ctx.root.join("test-hosts"), "127.0.0.1 localhost\n")?;
        write_json(
            &ctx.data.join("hosts-sources.json"),
            &json!({"sources":[{"id":"url-local","name":"Local","url":"https://example.test/hosts"}]}),
        )?;
        crate::atomic_write(
            &ctx.data.join("hosts-sources/url-local.txt"),
            b"1.2.3.4 private.example\n",
        )?;
        let state = execute(&ctx, &["assign", "flowseal-hosts=on", "url-local=on"])?;
        assert_eq!(state["count"], 1);
        let before = capture(&ctx)?;
        assert!(execute(&ctx, &["assign", "url-local="]).is_err());
        assert_eq!(capture(&ctx)?, before);
        Ok(())
    }

    #[test]
    fn overview_and_static_ping_are_local() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let ctx = Context::new(tmp.path().into());
        crate::atomic_write(&ctx.root.join("lists/news.txt"), b"example.com\n")?;
        let overview = execute(&ctx, &["overview"])?;
        assert_eq!(overview["lists"][0]["count"], 1);
        assert!(
            overview["providers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["type"] == "static")
        );
        assert_eq!(execute(&ctx, &["ping", "flowseal-hosts"])?["ok"], false);
        crate::atomic_write(
            &ctx.root.join("strategies/hosts/flowseal.txt"),
            b"::1 example.com\n",
        )?;
        assert_eq!(execute(&ctx, &["ping", "flowseal-hosts"])?["ok"], true);
        assert!(!ctx.data.exists());
        Ok(())
    }
    #[test]
    fn failed_state_save_restores_system_bytes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let ctx = Context::new(tmp.path().into());
        let p = ctx.root.join("test-hosts");
        fs::write(&p, b"# local\n")?;
        fs::create_dir_all(ctx.data.join("hosts.json"))?;
        assert!(file::commit(&ctx, b"# local\n", Some("# block\n"), &json!({})).is_err());
        assert_eq!(fs::read(&p)?, b"# local\n");
        Ok(())
    }
    #[test]
    fn trial_snapshot_validation_precedes_write() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let ctx = Context::new(tmp.path().into());
        let bad = json!({"state":{"assignments":{"evil":["../foo"]}},"block":null});
        assert!(restore(&ctx, &bad).is_err());
        assert!(!ctx.data.join("hosts.json").exists());
        Ok(())
    }
}
