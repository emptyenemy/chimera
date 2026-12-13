//! Strict decoding of private snapshots. Reject invalid known fields before
//! touching live files, ignore obsolete fields, and never echo rejected values.
use super::{known_config, share};
use crate::Context;
use anyhow::{Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::PathBuf;

const BAD: &str = "err.backup.invalid";
pub(super) const SECTIONS: [&str; 8] = [
    "lists", "dns", "hosts", "proxy", "telegram", "winws", "config", "filters",
];
pub(super) const FILES: [(&str, &str); 7] = [
    ("proxy", "proxy.json"),
    ("telegram", "tgproxy.json"),
    ("hosts", "hosts.json"),
    ("dns", "dns_providers.user.json"),
    ("winws", "winws.json"),
    ("config", "config.json"),
    ("filters", "winws-filters.json"),
];

pub(super) fn filename(sid: &str) -> Result<&'static str> {
    FILES
        .iter()
        .find_map(|&(id, file)| (id == sid).then_some(file))
        .ok_or_else(|| anyhow!(BAD))
}

fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 251
        && !matches!(s, "." | "..")
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
}

pub(super) fn section(file: &str) -> Result<&'static str> {
    if file.strip_suffix(".txt").is_some_and(valid_name) {
        return Ok("lists");
    }
    FILES
        .iter()
        .find_map(|&(id, f)| (f == file).then_some(id))
        .ok_or_else(|| anyhow!(BAD))
}

fn fill(defaults: Value, raw: &Value) -> Result<Value> {
    let mut full = defaults;
    for (key, value) in raw.as_object().ok_or_else(|| anyhow!(BAD))? {
        if full.get(key).is_some() {
            full[key] = value.clone();
        }
    }
    Ok(full)
}

fn names(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(|v| v.as_str().is_some_and(valid_name)))
}

fn hosts(raw: &Value) -> Result<Value> {
    let mut full = fill(
        json!({"assignments":{},"enabled":true,"background":{}}),
        raw,
    )?;
    ensure!(full["enabled"].is_boolean(), "{BAD}");
    for (id, value) in full["assignments"]
        .as_object()
        .ok_or_else(|| anyhow!(BAD))?
    {
        ensure!(
            valid_name(id) && id.len() <= 64 && (*value == true || names(value)),
            "{BAD}"
        );
    }
    let bg = fill(
        json!({"refresh_enabled":true,"refresh_interval":21600,"check_enabled":true,"check_interval":900,
        "autoswitch_enabled":false,"provider_order":[]}),
        &full["background"],
    )?;
    for key in ["refresh_enabled", "check_enabled", "autoswitch_enabled"] {
        ensure!(bg[key].is_boolean(), "{BAD}");
    }
    for key in ["refresh_interval", "check_interval"] {
        ensure!(bg[key].as_u64().unwrap_or(0) > 0, "{BAD}");
    }
    ensure!(names(&bg["provider_order"]), "{BAD}");
    full["background"] = bg;
    Ok(full)
}

fn dns(ctx: &Context, raw: &Value) -> Result<Value> {
    let items = raw.as_array().ok_or_else(|| anyhow!(BAD))?;
    ensure!(items.len() <= 200, "{BAD}");
    let mut ids = BTreeSet::new();
    let mut out = vec![];
    for item in items {
        let id = item["id"].as_str().ok_or_else(|| anyhow!(BAD))?;
        ensure!(id.len() <= 64 && valid_name(id) && ids.insert(id), "{BAD}");
        let mut provider = crate::providers::validate(ctx, item)?;
        provider["id"] = json!(id);
        for key in ["filter", "unblock"] {
            let v = item.get(key).cloned().unwrap_or(json!(false));
            ensure!(v.is_boolean(), "{BAD}");
            provider[key] = v;
        }
        out.push(provider);
    }
    Ok(Value::Array(out))
}

fn proxy(raw: &Value) -> Result<Value> {
    let v = fill(
        json!({"link":"","lists":[],"apps":[],"autostart":false,"mode":"pac","socks_port":2080,
        "subscription":"","servers":[],"direct_lists":[],"tun_ipv6":false}),
        raw,
    )?;
    ensure!(
        v["autostart"].is_boolean()
            && v["tun_ipv6"].is_boolean()
            && names(&v["direct_lists"])
            && matches!(v["socks_port"].as_u64(), Some(1..=65535))
            && v["subscription"].is_string()
            && v["servers"]
                .as_array()
                .is_some_and(|items| items.len() <= 200 && items.iter().all(Value::is_string)),
        "{BAD}"
    );
    let link = v["link"].as_str().ok_or_else(|| anyhow!(BAD))?;
    if !link.is_empty() {
        crate::proxy::parser::parse_link(link)?;
    }
    share::validate_section(
        "proxy",
        &json!({"mode":v["mode"],"lists":v["lists"],"apps":v["apps"]}),
    )?;
    Ok(v)
}

fn winws(raw: &Value) -> Result<Value> {
    let v = fill(
        json!({"engine":crate::winws::ENGINES[0],"youtube_ws":"ws-disorder","lists":[],"autostart":false,"last_strategy":null}),
        raw,
    )?;
    ensure!(
        matches!(v["engine"].as_str(), Some("zapret2" | "zapret1")) && v["autostart"].is_boolean(),
        "{BAD}"
    );
    let mut portable = json!({"lists":v["lists"], "youtube_ws":v["youtube_ws"]});
    if !v["last_strategy"].is_null() {
        portable["strategy"] = v["last_strategy"].clone();
    }
    share::validate_section("winws", &portable)?;
    Ok(v)
}

pub(super) fn filter_dir(ctx: &Context) -> PathBuf {
    ctx.root.join("strategies").join("hostlists")
}
pub(super) const FILTERS: [(&str, &str); 2] = [
    ("content", "ipset-all.txt"),
    ("loaded", "ipset-all.txt.backup"),
];

pub(super) fn read_filters(ctx: &Context) -> Result<Value> {
    let folder = filter_dir(ctx);
    ensure!(
        !folder.is_symlink() && !ctx.root.join("strategies").is_symlink(),
        "{BAD}"
    );
    let mut v = json!({});
    for (field, file) in FILTERS {
        let path = folder.join(file);
        ensure!(!path.is_symlink(), "{BAD}");
        v[field] = if path.try_exists()? {
            json!(String::from_utf8(super::backup::bounded_read(&path)?)?)
        } else {
            Value::Null
        };
    }
    let mut lines = v["content"]
        .as_str()
        .unwrap_or("")
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mode = match (lines.next(), lines.next()) {
        (None, _) => "any",
        (Some("203.0.113.113/32"), None) => "none",
        _ => "loaded",
    };
    v["ipset"] = json!(mode);
    Ok(v)
}

fn filters(v: &Value) -> Result<Value> {
    ensure!(
        v.as_object().is_some_and(|m| m.len() == 3)
            && matches!(v["ipset"].as_str(), Some("any" | "none" | "loaded")),
        "{BAD}"
    );
    for (field, _) in FILTERS {
        let val = v.get(field).ok_or_else(|| anyhow!(BAD))?;
        if val.is_null() {
            continue;
        }
        for line in val.as_str().ok_or_else(|| anyhow!(BAD))?.lines() {
            let entry = line.split('#').next().unwrap_or("").trim();
            ensure!(
                entry.is_empty()
                    || entry.parse::<IpAddr>().is_ok()
                    || entry.parse::<ipnet::IpNet>().is_ok(),
                "{BAD}"
            );
        }
    }
    Ok(v.clone())
}

pub(super) fn normalize(ctx: &Context, sid: &str, v: &Value) -> Result<Value> {
    match sid {
        "config" => known_config(v),
        "hosts" => hosts(v),
        "dns" => dns(ctx, v),
        "proxy" => proxy(v),
        "telegram" => crate::tg::normalize(ctx, v),
        "winws" => winws(v),
        "filters" => filters(v),
        _ => bail!("{BAD}"),
    }
    .map_err(|_| anyhow!(ctx.tr(BAD).replace("{name}", sid)))
}
