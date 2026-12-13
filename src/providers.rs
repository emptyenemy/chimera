//! Shared DNS and hosts provider catalogue. DNS settings are user data, while the
//! built-ins ship in the binary. Static hosts sources keep their own store.
use crate::{Context, config, hosts, read_json, write_json};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};
use std::fs::{File, OpenOptions};
use std::net::IpAddr;
use url::Url;

const USERS: &str = "dns_providers.user.json";
const BUILTINS: &str = include_str!("../modules/dns_providers.json");

// The CLI can also be used from two independent processes.
fn lock(ctx: &Context) -> Result<File> {
    std::fs::create_dir_all(&ctx.data)?;
    let path = ctx.data.join(".providers.lock");
    ensure!(!path.is_symlink(), "Invalid provider lock file");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

fn users(ctx: &Context, for_write: bool) -> Result<Vec<Value>> {
    let path = ctx.data.join(USERS);
    // A legacy profile can be read in place. Save the new copy on first edit.
    // Never import a user's real profile into an isolated CHIMERA_DATA directory.
    let path = if ctx.data == ctx.root.join("data") && !path.try_exists()? {
        ctx.root.join("modules").join(USERS)
    } else {
        path
    };
    let invalid = || anyhow::anyhow!(ctx.tr("err.backup.invalid").replace("{name}", USERS));
    if path.is_symlink() {
        return Err(invalid());
    }
    let raw = match read_json(&path, json!([])) {
        Ok(v) => v,
        Err(_) if !for_write => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let Value::Array(rows) = raw else {
        if for_write {
            return Err(invalid());
        }
        return Ok(Vec::new());
    };
    let mut valid = Vec::new();
    for row in rows {
        if row["id"].as_str().is_some_and(|s| !s.is_empty()) {
            valid.push(row);
        } else if for_write {
            // Don't silently destroy data that an older/newer version can read.
            return Err(invalid());
        }
    }
    Ok(valid)
}

fn builtins() -> Result<Vec<Value>> {
    let mut rows: Vec<Value> = serde_json::from_str(BUILTINS)?;
    for item in &mut rows {
        item["builtin"] = json!(true);
    }
    Ok(rows)
}

pub fn load_all(ctx: &Context) -> Result<Vec<Value>> {
    let mut out = builtins()?;
    let mut seen: HashSet<String> = out
        .iter()
        .filter_map(|p| p["id"].as_str().map(str::to_owned))
        .collect();
    for mut item in users(ctx, false)? {
        if let Some(id) = item["id"].as_str()
            && seen.insert(id.to_owned())
        {
            item["builtin"] = json!(false);
            out.push(item);
        }
    }
    Ok(out)
}

/// Public views must never contain a private DNS endpoint's query, fragment
/// or legacy credentials. Resolution and backups use the full, stored URL.
pub fn redact(ctx: &Context, p: &mut Value) {
    if ctx.show_secrets {
        return;
    }
    if let Some(raw) = p["doh"].as_str().filter(|s| !s.is_empty()) {
        p["doh"] = json!(public_doh(raw));
    }
}

fn public_doh(raw: &str) -> String {
    let Ok(mut url) = Url::parse(raw) else {
        return String::new();
    };
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return String::new();
    }
    if !url.username().is_empty() || url.password().is_some() {
        let _ = url.set_password(None);
        let _ = url.set_username("");
        url.set_query(None);
        url.set_fragment(None);
        url.to_string()
    } else {
        raw.split(['?', '#']).next().unwrap_or_default().to_owned()
    }
}

pub fn hidden_ids(ctx: &Context) -> Result<HashSet<String>> {
    Ok(config::load(ctx)?["providers_hidden"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect())
}

pub fn visible_dns(ctx: &Context) -> Result<Vec<Value>> {
    let hidden = hidden_ids(ctx)?;
    Ok(load_all(ctx)?
        .into_iter()
        .filter(|p| {
            let has_ips = ["servers", "ipv6"]
                .iter()
                .any(|key| p[key].as_array().is_some_and(|ips| !ips.is_empty()));
            has_ips
                && !(p["builtin"] == true && p["id"].as_str().is_some_and(|id| hidden.contains(id)))
        })
        .collect())
}

pub fn get(ctx: &Context, id: &str) -> Result<Value> {
    load_all(ctx)?
        .into_iter()
        .find(|p| p["id"] == id)
        .ok_or_else(|| {
            anyhow::anyhow!(
                ctx.tr("err.dns_providers.dns_provider_was_not_found")
                    .replace("{p0}", id)
            )
        })
}

fn parse_ips(ctx: &Context, value: &Value) -> Result<Vec<String>> {
    let invalid = || {
        ctx.tr("err.provider_util.does_not_look_like_an_ip_address")
            .replace("{p0}", "…")
    };
    let inputs = match value {
        Value::Null => return Ok(Vec::new()),
        Value::String(_) => std::slice::from_ref(value),
        Value::Array(items) => items.as_slice(),
        _ => bail!(invalid()),
    };
    let mut out = Vec::new();
    for item in inputs {
        let text = item.as_str().ok_or_else(|| anyhow::anyhow!(invalid()))?;
        for address in text
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .filter(|s| !s.is_empty())
        {
            ensure!(address.parse::<IpAddr>().is_ok(), "{}", invalid());
            out.push(address.to_owned());
        }
    }
    Ok(out)
}

fn endpoint<'a>(ctx: &Context, value: &'a Value, key: &str) -> Result<&'a str> {
    match value {
        Value::Null => Ok(""),
        Value::String(s) => Ok(s.trim()),
        _ => bail!(ctx.tr(key)),
    }
}

/// Validate fresh entries as well as provider records in shared configurations.
/// Do not echo untrusted input (in particular DoH URLs) in errors.
pub fn validate(ctx: &Context, p: &Value) -> Result<Value> {
    let name = p["name"].as_str().unwrap_or_default().trim();
    ensure!(
        !name.is_empty() && name.chars().count() <= 64 && !name.chars().any(char::is_control),
        "{}",
        ctx.tr("err.dns_providers.enter_a_provider_name")
    );
    let servers = parse_ips(ctx, &p["servers"])?;
    let ipv6 = parse_ips(ctx, &p["ipv6"])?;
    let doh_error = "err.provider_util.a_doh_address_must_have_the_form_https_host_dns";
    let doh = endpoint(ctx, &p["doh"], doh_error)?;
    if !doh.is_empty() {
        let valid = !doh.chars().any(char::is_whitespace)
            && !doh.contains('\\')
            && doh
                .split_once("://")
                .is_some_and(|(_, rest)| !rest.starts_with('/'))
            && Url::parse(doh).is_ok_and(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.has_host()
                    && url.username().is_empty()
                    && url.password().is_none()
            });
        ensure!(valid, "{}", ctx.tr(doh_error));
    }
    let dot_error = "err.provider_util.a_dot_address_must_be_a_hostname_such_as_dns_exa";
    let dot = endpoint(ctx, &p["dot"], dot_error)?.to_ascii_lowercase();
    if !dot.is_empty() {
        let host = dot.strip_suffix('.').unwrap_or(&dot);
        ensure!(
            host.len() <= 253
                && host.contains('.')
                && host.split('.').all(|label| (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')),
            "{}",
            ctx.tr(dot_error)
        );
    }
    ensure!(
        !servers.is_empty() || !ipv6.is_empty() || !doh.is_empty() || !dot.is_empty(),
        "{}",
        ctx.tr("err.dns_providers.specify_an_ip_server_ipv4_ipv6_or_a_doh_dot_addr")
    );
    let mut record = json!({
        "name": name, "servers": servers, "ipv6": ipv6,
        "doh": doh, "dot": dot, "filter": p["filter"] == true,
        "unblock": p["unblock"] == true,
    });
    if let Some(id) = p["id"].as_str() {
        record["id"] = json!(id);
    }
    Ok(record)
}

fn unique_id(name: &str, existing: &HashSet<&str>) -> String {
    let mut base = name
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if base.is_empty() {
        base = "dns".into();
    }
    let mut candidate = base.clone();
    let mut next = 2;
    while existing.contains(candidate.as_str()) {
        let suffix = format!("-{next}");
        candidate = format!("{}{}", &base[..base.len().min(64 - suffix.len())], suffix);
        next += 1;
    }
    candidate
}

// A binding can fail to resynchronize (invalid hosts file, unavailable resolver,
// no permission). Do not leave an uncommitted endpoint in use after that failure.
fn persist(ctx: &Context, rows: Vec<Value>, notify: Option<&str>) -> Result<Value> {
    let path = ctx.data.join(USERS);
    let previous = if notify.is_some() && path.try_exists()? {
        Some(std::fs::read(&path)?)
    } else {
        None
    };
    write_json(&path, &Value::Array(rows))?;
    let Some(id) = notify else {
        return Ok(Value::Null);
    };
    match hosts::provider_changed(ctx, id) {
        Ok(state) => Ok(state),
        Err(error) => {
            if let Some(bytes) = previous {
                crate::atomic_write(&path, &bytes)?;
            } else {
                std::fs::remove_file(path)?;
            }
            Err(error)
        }
    }
}

fn save(ctx: &Context, mut item: Value, id: Option<&str>) -> Result<Value> {
    let _lock = lock(ctx)?;
    let mut rows = users(ctx, true)?;
    let mut reserved = builtins()?;
    reserved.extend(hosts::sources::providers(ctx)?);
    if let Some(id) = id {
        let error =
            || anyhow::anyhow!(ctx.tr("err.dns_providers.built_in_providers_cannot_be_edited"));
        if reserved.iter().any(|p| p["id"] == id) {
            return Err(error());
        }
        let current = rows.iter_mut().find(|p| p["id"] == id).ok_or_else(error)?;
        item["id"] = json!(id);
        // Keep a private endpoint intact if the editor only changed the name or flags.
        // An explicit edit with --show-secrets can clear the query.
        if !ctx.show_secrets
            && let Some(previous) = current["doh"].as_str()
            && item["doh"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s == public_doh(previous))
        {
            item["doh"] = json!(previous);
        }
        *current = item.clone();
    } else {
        let ids = reserved
            .iter()
            .chain(&rows)
            .filter_map(|p| p["id"].as_str())
            .collect();
        item["id"] = json!(unique_id(item["name"].as_str().unwrap_or_default(), &ids));
        rows.push(item.clone());
    }
    persist(ctx, rows, id)?;
    redact(ctx, &mut item);
    Ok(item)
}

fn delete(ctx: &Context, id: &str, dns_only: bool) -> Result<Value> {
    let _lock = lock(ctx)?;
    if !dns_only
        && hosts::sources::providers(ctx)?
            .iter()
            .any(|p| p["id"] == id && p["builtin"] == false)
    {
        hosts::sources::delete(ctx, id)?;
        return hosts::provider_changed(ctx, id);
    }
    let mut rows = users(ctx, true)?;
    ensure!(
        !builtins()?.iter().any(|p| p["id"] == id) && rows.iter().any(|p| p["id"] == id),
        "{}",
        ctx.tr("err.dns_providers.built_in_providers_cannot_be_deleted")
    );
    rows.retain(|p| p["id"] != id);
    persist(ctx, rows, (!dns_only).then_some(id))
}

fn assigned_count(value: &Value) -> usize {
    match value {
        Value::Array(items) => items.len(),
        Value::Bool(true) => 1,
        _ => 0,
    }
}

fn listing(ctx: &Context) -> Result<Value> {
    let assignments = hosts::assignments(ctx)?;
    let hidden = hidden_ids(ctx)?;
    let mut items = Vec::new();
    for (kind, providers) in [
        ("dns", load_all(ctx)?),
        ("static", hosts::sources::providers(ctx)?),
    ] {
        for mut p in providers {
            let Some(id) = p["id"].as_str() else { continue };
            let count = assigned_count(&assignments[id]);
            p["hidden"] = json!(p["builtin"] == true && hidden.contains(id));
            p["kind"] = json!(kind);
            p["hosts_lists"] = json!(count);
            redact(ctx, &mut p);
            items.push(p);
        }
    }
    Ok(Value::Array(items))
}

fn hide(ctx: &Context, id: &str, hidden: bool) -> Result<Value> {
    let _lock = lock(ctx)?;
    let mut reserved = builtins()?;
    reserved.extend(hosts::sources::providers(ctx)?);
    let known: HashSet<&str> = reserved
        .iter()
        .filter(|p| p["builtin"] == true)
        .filter_map(|p| p["id"].as_str())
        .collect();
    ensure!(
        known.contains(id),
        "{}",
        ctx.tr("err.dns_providers.only_built_in_providers_can_be_hidden")
    );
    if hidden {
        ensure!(
            assigned_count(&hosts::assignments(ctx)?[id]) == 0,
            "{}",
            ctx.tr("err.hosts.manager.unassign_before_hiding")
        );
    }
    let mut ids: BTreeSet<_> = hidden_ids(ctx)?
        .into_iter()
        .filter(|v| known.contains(v.as_str()))
        .collect();
    if hidden {
        ids.insert(id.to_owned());
    } else {
        ids.remove(id);
    }
    config::set_values(ctx, &json!({"providers_hidden":ids}))?;
    Ok(json!(ids))
}

fn parse_form(ctx: &Context, group: &str, action: &str, args: &[String]) -> Result<Value> {
    let mut raw = json!({});
    let mut fields = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if let Some(key) = arg.strip_prefix("--") {
            let (key, value) = key
                .split_once('=')
                .map_or((key, None), |(k, v)| (k, Some(v)));
            match key {
                "ipv6" | "dot" | "doh" if group != "hosts" => {
                    let v = value
                        .or_else(|| it.next().map(String::as_str))
                        .ok_or_else(|| {
                            anyhow::anyhow!(ctx.tr("cli.usage.no_value").replace("{flag}", arg))
                        })?;
                    raw[key] = json!(v);
                }
                "unblock" | "filtering" if group != "hosts" && value.is_none() => {
                    raw[if key == "filtering" { "filter" } else { key }] = json!(true);
                }
                _ => bail!(ctx.tr("cli.usage.unrecognized").replace("{args}", "--…")),
            }
        } else {
            fields.push(arg.as_str());
        }
    }
    let (id, fields) = if action == "edit" {
        let (id, rest) = fields
            .split_first()
            .ok_or_else(|| anyhow::anyhow!("providers edit <id>"))?;
        (Some(*id), rest)
    } else {
        (None, fields.as_slice())
    };
    let (name, mut servers) = fields
        .split_first()
        .ok_or_else(|| anyhow::anyhow!(ctx.tr("err.dns_providers.enter_a_provider_name")))?;
    raw["name"] = json!(name);
    if group == "hosts" {
        let (doh, rest) = servers
            .split_first()
            .ok_or_else(|| anyhow::anyhow!("hosts provider-add <name> <doh> <ip>"))?;
        raw["doh"] = json!(doh);
        raw["unblock"] = json!(true);
        servers = rest;
    }
    ensure!(
        group == "providers" || !servers.is_empty(),
        "{}",
        ctx.tr("cli.usage.missing")
            .replace("{names}", &ctx.tr("cli.argname.servers"))
    );
    raw["servers"] = json!(servers);
    save(ctx, validate(ctx, &raw)?, id)
}

pub fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    let [group, action, rest @ ..] = args else {
        bail!("providers --help")
    };
    match (group.as_str(), action.as_str(), rest) {
        ("providers", "list", []) => listing(ctx),
        ("providers", "add" | "edit", _) | ("dns" | "hosts", "provider-add", _) => {
            parse_form(ctx, group, action, rest)
        }
        ("providers", "delete", [id]) | ("hosts", "provider-delete", [id]) => {
            delete(ctx, id, false)
        }
        ("dns", "provider-delete", [id]) => delete(ctx, id, true),
        ("providers", "hide", [id]) => hide(ctx, id, true),
        ("providers", "hide", [id, flag]) => {
            let hidden = match flag.trim().to_lowercase().as_str() {
                "on" | "true" | "1" | "yes" | "да" => true,
                "off" | "false" | "0" | "no" | "нет" => false,
                _ => bail!(ctx.tr("cli.usage.need_onoff")),
            };
            hide(ctx, id, hidden)
        }
        _ => bail!("providers --help"),
    }
}

#[cfg(test)]
mod tests;
