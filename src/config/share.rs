//! Portable schema 1. Only whitelisted fields leave the machine. Preview and
//! application both consume the same sanitized document, never the input JSON.
use crate::Context;
use anyhow::{Context as _, Result, bail, ensure};
use semver::Version;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;

const SECTIONS: [&str; 6] = ["lists", "proxy", "hosts", "dns", "telegram", "winws"];
const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_LISTS: usize = 200;
const MAX_LINES: usize = 20_000;
const TG_FLAGS: [&str; 5] = [
    "disable_secure",
    "fallback_cfproxy",
    "cfproxy_h2_media",
    "proxy_protocol",
    "force_test_dc",
];
const TG_SENSITIVE: [&str; 4] = [
    "cfproxy_user_domains",
    "cfproxy_worker_domains",
    "fake_tls_domain",
    "dc_redirects",
];
const PROVIDER: [&str; 7] = ["id", "name", "servers", "ipv6", "doh", "dot", "filter"];

macro_rules! msg {
    ($ctx:expr, $key:literal) => {
        $ctx.tr(concat!("msg.modules.shareconfig.", $key))
    };
    ($ctx:expr, $key:literal, $a:expr) => {
        msg!($ctx, $key).replace("{p0}", &$a.to_string())
    };
    ($ctx:expr, $key:literal, $a:expr, $b:expr) => {
        msg!($ctx, $key, $a).replace("{p1}", &$b.to_string())
    };
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

// Invalid values and unknown keys originate in untrusted files. Keep them
// useful for locating errors without printing links or terminal escapes.
fn diagnostic(s: &str) -> String {
    let value = s
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect::<String>();
    if value.contains([':', '=', '@']) {
        crate::diagnostics::mask(&value)
    } else {
        value
    }
}
fn items(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn strings(v: &Value) -> Vec<&str> {
    items(v).iter().filter_map(Value::as_str).collect()
}
fn fields(v: &Value) -> impl Iterator<Item = (&String, &Value)> {
    v.as_object().into_iter().flatten()
}
fn pick(v: &Value, keys: &[&str]) -> Value {
    Value::Object(
        fields(v)
            .filter(|(k, _)| keys.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    )
}

fn current(ctx: &Context, selected: &[&str]) -> Result<Value> {
    let capture = |sid: &str| super::backup::capture_state(ctx, sid);
    let mut state = json!({"known":{}});
    if selected
        .iter()
        .any(|s| matches!(*s, "lists" | "hosts" | "proxy" | "winws"))
    {
        let names = crate::lists::available_lists(ctx)?;
        let mut lists = json!({});
        for name in &names {
            if valid_name(name) {
                lists[name] = if selected.contains(&"lists") {
                    Value::String(crate::lists::read_raw(ctx, name)?)
                } else {
                    Value::Null
                };
            }
        }
        state["lists"] = lists;
    }
    if selected.contains(&"proxy") {
        state["proxy"] = pick(&capture("proxy")?, &["mode", "lists", "apps"]);
    }
    if selected.contains(&"telegram") {
        let tg = capture("telegram")?;
        let keys: Vec<_> = TG_FLAGS.into_iter().chain(TG_SENSITIVE).collect();
        state["telegram"] = json!({"port":tg["port"],"advanced":pick(&tg,&keys)});
    }
    if selected.contains(&"hosts") || selected.contains(&"dns") {
        // Compare original endpoints internally. Redacting first would treat
        // different private profiles at one DNS service as the same resolver.
        let providers = crate::providers::load_all(ctx)?;
        let mut ids = Vec::new();
        let mut hosts = Vec::new();
        let mut dns = Vec::new();
        for p in &providers {
            ids.push(&p["id"]);
            if p["builtin"] != true {
                let target = if p["unblock"] == true {
                    &mut hosts
                } else {
                    &mut dns
                };
                target.push(pick(p, &PROVIDER));
            }
        }
        if selected.contains(&"hosts") {
            // Static providers only accept a boolean; portable list
            // assignments may target DNS providers exclusively.
            state["known"]["provider_ids"] = json!(ids);
            state["hosts"] =
                json!({"providers":hosts, "assignments":crate::hosts::assignments(ctx)?});
        }
        state["dns"] = json!({"providers":dns});
    }
    if selected.contains(&"winws") {
        let w = capture("winws")?;
        let app = super::load(ctx)?;
        let strategies = ctx.run(&["winws".into(), "strategies".into()])?;
        state["known"]["strategies"] = json!(
            items(&strategies)
                .iter()
                .map(|s| &s["id"])
                .collect::<Vec<_>>()
        );
        state["winws"] = json!({"strategy":w["last_strategy"],"lists":w["lists"],"youtube_ws":w["youtube_ws"],
            "game":{"mode":app["game_filter"].as_str().unwrap_or("off"),
                "tcp":app["game_filter_tcp"].as_str().unwrap_or("1024-65535"),
                "udp":app["game_filter_udp"].as_str().unwrap_or("1024-65535")},
            "ipset": capture("filters")?["ipset"]});
    }
    Ok(state)
}

fn version(raw: &str) -> Option<Version> {
    Version::parse(raw.trim().strip_prefix('v').unwrap_or(raw.trim())).ok()
}

fn export(state: &Value, selected: &[&str], app: &str, list_names: Option<&[&str]>) -> Value {
    let mut out = json!({});
    let mut refs = HashSet::new();
    for &sid in selected {
        let section = &state[sid];
        match sid {
            "proxy" | "winws" => {
                refs.extend(strings(&section["lists"]));
                out[sid] = if sid == "proxy" {
                    pick(section, &["mode", "lists", "apps"])
                } else {
                    let mut w = pick(section, &["strategy", "lists", "ipset", "youtube_ws"]);
                    w["game"] = pick(&section["game"], &["mode", "tcp", "udp"]);
                    w
                };
            }
            "hosts" | "dns" => {
                let providers: Vec<_> = items(&section["providers"])
                    .iter()
                    .map(|p| pick(p, &PROVIDER))
                    .collect();
                out[sid] = json!({"providers":providers});
                if sid == "hosts" {
                    // Static hosts sources are machine-local; only share list bindings.
                    let mut mapped = json!({});
                    for (pid, names) in
                        fields(&section["assignments"]).filter(|(_, v)| v.is_array())
                    {
                        refs.extend(strings(names));
                        mapped[pid] = names.clone();
                    }
                    out[sid]["assignments"] = mapped;
                }
            }
            "telegram" => {
                let keys: Vec<_> = TG_FLAGS.into_iter().chain(TG_SENSITIVE).collect();
                out[sid] =
                    json!({"port":section["port"],"advanced":pick(&section["advanced"], &keys)});
            }
            _ => {}
        }
    }
    if selected.contains(&"lists") {
        let wanted = list_names
            .map(|names| names.iter().copied().collect())
            .unwrap_or(refs);
        let mut lists = json!({});
        for name in wanted {
            if let Some(contents) = state["lists"][name].as_str() {
                lists[name] = json!(contents);
            }
        }
        out["lists"] = json!({"items":lists});
    }
    json!({"schema":1,"app_version":app,"min_app_version":version(app).map(|_|app),"sections":out})
}

fn valid_name(s: &str) -> bool {
    !s.starts_with("--") && crate::lists::valid_name(s)
}

fn valid_id(id: &str) -> bool {
    id.len() <= 64
        && !id.is_empty()
        && !matches!(id, "." | "..")
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn clean_text(raw: &str) -> (String, usize) {
    let mut out = String::new();
    let mut dropped = 0;
    for line in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line.starts_with('#') {
            out.extend(line.chars().filter(|c| !c.is_control()).take(200));
        } else if line.len() <= 253
            && line
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._*:/-[]".contains(&c))
        {
            out.push_str(line);
        } else {
            dropped += 1;
            continue;
        }
        out.push('\n');
    }
    (out, dropped)
}

#[derive(Default)]
struct Parsed {
    sections: Value,
    app_version: Value,
    invalid: Vec<String>,
    unknown_sections: Vec<String>,
    unknown_fields: BTreeMap<String, Vec<String>>,
    error: Option<String>,
    too_new: bool,
}

impl Parsed {
    fn failed(mut self, msg: String, too_new: bool) -> Self {
        self.error = Some(msg);
        self.too_new = too_new;
        self
    }

    fn unknown(&mut self, sid: &str, v: &Value, prefix: &str, allowed: &[&str]) {
        for (k, _) in fields(v) {
            if !allowed.contains(&k.as_str()) {
                self.unknown_fields
                    .entry(sid.to_string())
                    .or_default()
                    .push(format!("{prefix}{}", diagnostic(k)));
            }
        }
    }

    fn names<'a>(&mut self, ctx: &Context, v: &'a Value, path: &str) -> Option<Vec<&'a str>> {
        let Some(list) = v.as_array() else {
            self.invalid
                .push(msg!(ctx, "expected_a_list_of_names", path));
            return None;
        };
        let mut names = Vec::new();
        for item in list {
            if valid_name(text(item)) {
                names.push(text(item));
            } else {
                self.invalid
                    .push(msg!(ctx, "invalid_name", path, diagnostic(text(item))));
            }
        }
        Some(names)
    }

    fn lists(&mut self, ctx: &Context, raw: &Value) -> Value {
        let mut clean = json!({});
        if !raw.is_object() && !raw.is_null() {
            self.invalid
                .push(msg!(ctx, "lists_items_expected_an_object"));
        }
        for (i, (name, v)) in fields(raw).enumerate() {
            if !valid_name(name) {
                self.invalid
                    .push(msg!(ctx, "list_invalid_name", diagnostic(name)));
                continue;
            }
            let Some(contents) = v
                .as_str()
                .filter(|s| i < MAX_LISTS && s.lines().take(MAX_LINES + 1).count() <= MAX_LINES)
            else {
                self.invalid
                    .push(msg!(ctx, "list_invalid_or_oversized_content", name));
                continue;
            };
            let (contents, dropped) = clean_text(contents);
            if dropped != 0 {
                self.invalid.push(msg!(
                    ctx,
                    "list_lines_with_invalid_characters_dropped",
                    name,
                    dropped
                ));
            }
            clean[name] = Value::String(contents);
        }
        json!({"items":clean})
    }

    fn providers(&mut self, ctx: &Context, sid: &str, raw: &Value) -> Value {
        let mut providers = Vec::new();
        if raw.get("providers").is_some_and(|p| !p.is_array()) {
            self.invalid
                .push(msg!(ctx, "providers_expected_a_list", sid));
        }
        for (idx, p) in items(&raw["providers"]).iter().enumerate() {
            let path = format!("{sid}.providers[{idx}]");
            if !p.is_object() {
                self.invalid.push(msg!(ctx, "expected_an_object", path));
                continue;
            }
            self.unknown(sid, p, &format!("providers[{idx}]."), &PROVIDER);
            let name = text(&p["name"]).trim();
            if name.is_empty()
                || name.starts_with("--")
                || name.contains("://")
                || name.chars().count() > 64
                || name.chars().any(char::is_control)
            {
                self.invalid.push(msg!(ctx, "missing_name", path));
                continue;
            }
            let mut input = pick(p, &PROVIDER);
            input["name"] = json!(name);
            if !valid_id(text(&p["id"])) {
                input.as_object_mut().unwrap().remove("id");
            }
            match crate::providers::validate(ctx, &input) {
                Ok(clean) => {
                    let mut clean = pick(&clean, &PROVIDER);
                    if !clean["id"].is_string() {
                        clean["id"] = json!("");
                    }
                    providers.push(clean);
                }
                Err(e) => self.invalid.push(format!("{path}: {e}")),
            }
        }
        let mut out = json!({"providers":providers});
        if sid == "hosts" {
            let mut mapped = json!({});
            if raw.get("assignments").is_some_and(|a| !a.is_object()) {
                self.invalid
                    .push(msg!(ctx, "hosts_assignments_expected_an_object"));
            }
            for (id, v) in fields(&raw["assignments"]) {
                if !valid_id(id) {
                    self.invalid.push(msg!(
                        ctx,
                        "hosts_assignments_invalid_provider",
                        diagnostic(id)
                    ));
                } else if let Some(names) = self
                    .names(ctx, v, &format!("hosts.assignments[{id}]"))
                    .filter(|n| !n.is_empty())
                {
                    mapped[id] = json!(names);
                }
            }
            out["assignments"] = mapped;
        }
        out
    }

    fn telegram(&mut self, ctx: &Context, raw: &Value) -> Value {
        let mut out = json!({});
        if let Some(port) = raw.get("port") {
            if matches!(port.as_u64(), Some(1..=65535)) {
                out["port"] = port.clone();
            } else {
                self.invalid.push(msg!(
                    ctx,
                    "telegram_port_invalid_port",
                    port.as_i64().map(|p| p.to_string()).unwrap_or_default()
                ));
            }
        }
        let Some(adv) = raw.get("advanced") else {
            return out;
        };
        if !adv.is_object() {
            self.invalid
                .push(msg!(ctx, "telegram_advanced_expected_an_object"));
            return out;
        }
        let mut clean = json!({});
        for (k, v) in fields(adv) {
            match k.as_str() {
                key if TG_FLAGS.contains(&key) => {
                    if v.is_boolean() {
                        clean[k] = v.clone();
                    } else {
                        self.invalid
                            .push(msg!(ctx, "telegram_advanced_expected_yes_no", k));
                    }
                }
                "cfproxy_user_domains" | "cfproxy_worker_domains" => {
                    if v.as_array().is_some_and(|a| a.iter().all(Value::is_string))
                        && let Ok(mut normalized) = crate::tg::normalize(ctx, &json!({(k):v}))
                    {
                        clean[k] = normalized[k].take();
                    } else {
                        self.invalid.push(msg!(
                            ctx,
                            "telegram_advanced_expected_a_list_of_domains",
                            k
                        ));
                    }
                }
                "fake_tls_domain" => {
                    if v.is_string()
                        && let Ok(mut normalized) = crate::tg::normalize(ctx, &json!({(k):v}))
                    {
                        clean[k] = normalized[k].take();
                    } else {
                        self.invalid.push(msg!(
                            ctx,
                            "telegram_advanced_fake_tls_domain_expected_a_str"
                        ));
                    }
                }
                "dc_redirects" => {
                    if !v.is_object() {
                        self.invalid.push(msg!(
                            ctx,
                            "telegram_advanced_dc_redirects_expected_an_objec"
                        ));
                        continue;
                    }
                    let mut map = json!({});
                    for (dc, ip) in fields(v) {
                        if matches!(dc.as_str(), "1" | "2" | "3" | "4" | "5")
                            && text(ip).parse::<std::net::Ipv4Addr>().is_ok()
                        {
                            map[dc] = ip.clone();
                        } else {
                            self.invalid.push(msg!(
                                ctx,
                                "telegram_advanced_dc_redirects_invalid",
                                diagnostic(dc),
                                "…"
                            ));
                        }
                    }
                    clean[k] = map;
                }
                _ => self
                    .unknown_fields
                    .entry("telegram".into())
                    .or_default()
                    .push(format!("advanced.{}", diagnostic(k))),
            }
        }
        out["advanced"] = clean;
        out
    }

    fn section(&mut self, ctx: &Context, sid: &str, raw: &Value) -> Value {
        if !raw.is_object() {
            self.invalid.push(msg!(ctx, "expected_an_object", sid));
            return json!({});
        }
        let allowed: &[&str] = match sid {
            "lists" => &["items"],
            "proxy" => &["mode", "lists", "apps"],
            "hosts" => &["providers", "assignments"],
            "dns" => &["providers"],
            "telegram" => &["port", "advanced"],
            "winws" => &["strategy", "lists", "game", "ipset", "youtube_ws"],
            _ => unreachable!(),
        };
        self.unknown(sid, raw, "", allowed);
        let mut out = json!({});
        if let Some(v) = raw.get("lists")
            && matches!(sid, "proxy" | "winws")
            && let Some(names) = self.names(ctx, v, &format!("{sid}.lists"))
        {
            out["lists"] = json!(names);
        }
        match sid {
            "lists" => self.lists(ctx, &raw["items"]),
            "hosts" | "dns" => self.providers(ctx, sid, raw),
            "telegram" => self.telegram(ctx, raw),
            "proxy" => {
                if let Some(mode) = raw.get("mode") {
                    if matches!(text(mode), "pac" | "split" | "tun") {
                        out["mode"] = mode.clone();
                    } else {
                        self.invalid.push(msg!(
                            ctx,
                            "proxy_mode_unknown_mode",
                            diagnostic(text(mode))
                        ));
                    }
                }
                if let Some(apps) = raw.get("apps") {
                    if let Some(list) = apps.as_array() {
                        let mut valid = Vec::new();
                        for app in list {
                            let s = text(app).trim();
                            if !s.starts_with("--") && crate::proxy::valid_app(s) {
                                valid.push(s);
                            } else {
                                self.invalid.push(msg!(
                                    ctx,
                                    "proxy_apps_invalid_name",
                                    diagnostic(s)
                                ));
                            }
                        }
                        out["apps"] = json!(valid);
                    } else {
                        self.invalid.push(msg!(ctx, "proxy_apps_expected_a_list"));
                    }
                }
                out
            }
            "winws" => {
                if let Some(s) = raw.get("strategy").filter(|s| !s.is_null()) {
                    if valid_id(text(s)) {
                        out["strategy"] = s.clone();
                    } else {
                        self.invalid.push(msg!(
                            ctx,
                            "winws_strategy_invalid_name",
                            diagnostic(text(s))
                        ));
                    }
                }
                if let Some(mode) = raw.get("youtube_ws") {
                    if matches!(
                        text(mode),
                        "disabled" | "ws-disorder" | "ws-disorder2" | "ws-fake"
                    ) {
                        out["youtube_ws"] = mode.clone()
                    } else {
                        self.invalid.push("winws.youtube_ws".into())
                    }
                }
                if let Some(mode) = raw.get("ipset") {
                    if matches!(text(mode), "none" | "any" | "loaded") {
                        out["ipset"] = mode.clone();
                    } else {
                        self.invalid.push(msg!(
                            ctx,
                            "winws_ipset_invalid_mode",
                            diagnostic(text(mode))
                        ));
                    }
                }
                if let Some(game) = raw.get("game") {
                    if !game.is_object() {
                        self.invalid
                            .push(msg!(ctx, "winws_game_expected_an_object"));
                        return out;
                    }
                    self.unknown(sid, game, "game.", &["mode", "tcp", "udp"]);
                    let mut g = json!({});
                    if let Some(m) = game.get("mode") {
                        if matches!(text(m), "off" | "all" | "tcp" | "udp") {
                            g["mode"] = m.clone();
                        } else {
                            self.invalid.push(msg!(
                                ctx,
                                "winws_game_mode_invalid_value",
                                diagnostic(text(m))
                            ));
                        }
                    }
                    for key in ["tcp", "udp"] {
                        if let Some(v) = game.get(key) {
                            match crate::winws::validate_game_range(text(v)) {
                                Ok(range) => g[key] = json!(range),
                                Err(err) => self.invalid.push(format!("winws.game.{key}: {err}")),
                            }
                        }
                    }
                    out["game"] = g;
                }
                out
            }
            _ => unreachable!(),
        }
    }
}

pub(super) fn validate_section(sid: &str, section: &Value) -> Result<()> {
    ensure!(SECTIONS.contains(&sid), "Unknown section");
    let mut parsed = Parsed::default();
    parsed.section(&Context::new(Default::default()), sid, section);
    ensure!(
        parsed.invalid.is_empty() && parsed.unknown_fields.is_empty(),
        "Invalid {sid} settings"
    );
    Ok(())
}

fn parse(ctx: &Context, bytes: &[u8], app: &str) -> Parsed {
    let mut p = Parsed::default();
    if bytes.len() > MAX_BYTES {
        return p.failed(
            msg!(ctx, "the_file_is_too_large_for_a_chimera_configuratio"),
            false,
        );
    }
    let Ok(raw) = serde_json::from_slice::<Value>(bytes) else {
        return p.failed(
            msg!(ctx, "not_a_chimera_configuration_could_not_read_the_f"),
            false,
        );
    };
    let Some(schema) = raw["schema"].as_i64() else {
        return p.failed(
            msg!(ctx, "not_a_chimera_configuration_missing_schema_versi"),
            false,
        );
    };
    p.app_version = json!(raw["app_version"].as_str().map(diagnostic));
    if schema > 1 {
        return p.failed(
            msg!(
                ctx,
                "this_configuration_was_created_by_a_newer_chimer",
                schema
            ),
            true,
        );
    }
    if schema < 1 {
        return p.failed(msg!(ctx, "unknown_configuration_schema_version"), false);
    }
    let min_v = text(&raw["min_app_version"]);
    if let (Some(required), Some(current)) = (version(min_v), version(app))
        && required > current
    {
        return p.failed(
            msg!(
                ctx,
                "the_configuration_requires_chimera_or_newer_curr",
                min_v,
                app
            ),
            true,
        );
    }
    p.sections = json!({});
    for (sid, raw) in fields(&raw["sections"]) {
        if SECTIONS.contains(&sid.as_str()) {
            let clean = p.section(ctx, sid, raw);
            p.sections[sid] = clean;
        } else {
            p.unknown_sections.push(diagnostic(sid));
        }
    }
    p
}

fn entries(raw: &str) -> impl Iterator<Item = &str> {
    raw.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
}

fn additions<'a>(incoming: &'a str, existing: &'a str) -> Vec<&'a str> {
    let mut have: HashSet<_> = entries(existing).collect();
    entries(incoming)
        .filter(|entry| have.insert(entry))
        .collect()
}

fn sorted(v: &Value) -> Vec<&str> {
    let mut names = strings(v);
    names.sort_unstable();
    names
}

fn same_provider(a: &Value, b: &Value) -> bool {
    text(&a["name"]).trim().to_lowercase() == text(&b["name"]).trim().to_lowercase()
        && ["servers", "ipv6"]
            .iter()
            .all(|&k| sorted(&a[k]) == sorted(&b[k]))
        && ["doh", "dot"].iter().all(|&k| text(&a[k]) == text(&b[k]))
        && (a["filter"] == true) == (b["filter"] == true)
}

fn provider_label(ctx: &Context, p: &Value) -> String {
    let mut p = p.clone();
    crate::providers::redact(ctx, &mut p);
    let mut endpoints = strings(&p["servers"]);
    endpoints.extend(strings(&p["ipv6"]));
    for key in ["doh", "dot"] {
        if let Some(s) = p[key].as_str().filter(|s| !s.is_empty()) {
            endpoints.push(s);
        }
    }
    format!("«{}» ({})", text(&p["name"]), endpoints.join(", "))
}

fn preview(ctx: &Context, p: &Parsed, current: &Value) -> Value {
    let mut out = Vec::new();
    let mut needs_confirm = false;
    let known = &current["known"];
    let have_lists: HashSet<_> = fields(&current["lists"])
        .chain(fields(&p.sections["lists"]["items"]))
        .map(|(k, _)| k.as_str())
        .collect();
    for sid in SECTIONS {
        let Some(section) = p.sections.get(sid) else {
            continue;
        };
        let cur = &current[sid];
        let mut changes = Vec::new();
        let mut confirm = Vec::new();
        let mut skipped = Vec::new();
        if matches!(sid, "proxy" | "winws") {
            for name in strings(&section["lists"]) {
                if !have_lists.contains(name) {
                    skipped.push(msg!(ctx, "list_is_missing_and_was_not_included", name));
                }
            }
            for key in ["lists", "apps"] {
                if section.get(key).is_some() && sorted(&section[key]) != sorted(&cur[key]) {
                    let prefix = if key == "lists" {
                        msg!(ctx, "selected_lists")
                    } else {
                        msg!(ctx, "applications")
                    };
                    let mut joined = strings(&section[key]).join(", ");
                    if joined.is_empty() {
                        joined = msg!(ctx, "none");
                    }
                    changes.push(prefix + &joined);
                }
            }
        }
        match sid {
            "lists" => {
                for (name, v) in fields(&section["items"]) {
                    let contents = text(v);
                    if let Some(old) = cur[name].as_str() {
                        let count = additions(contents, old).len();
                        if count > 0 {
                            changes.push(msg!(ctx, "entries_will_be_added", name, count));
                        }
                    } else {
                        changes.push(msg!(
                            ctx,
                            "new_list_entries",
                            name,
                            entries(contents).count()
                        ));
                    }
                }
            }
            "proxy" => {
                if let Some(mode) = section["mode"].as_str()
                    && cur["mode"] != mode
                {
                    changes.push(msg!(ctx, "mode", text(&cur["mode"]), mode));
                }
            }
            "hosts" | "dns" => {
                let mut ids: HashSet<_> = strings(&known["provider_ids"]).into_iter().collect();
                for provider in items(&section["providers"]) {
                    if !items(&cur["providers"])
                        .iter()
                        .any(|other| same_provider(provider, other))
                    {
                        confirm.push(msg!(
                            ctx,
                            "external_provider_overrides_dns_responses",
                            provider_label(ctx, provider)
                        ));
                    }
                    ids.insert(text(&provider["id"]));
                }
                for (id, lists) in fields(&section["assignments"]) {
                    if !ids.contains(id.as_str()) {
                        skipped.push(msg!(ctx, "assignment_to_unknown_provider", id));
                    } else {
                        changes.push(format!("«{id}» ← {}", strings(lists).join(", ")));
                    }
                }
            }
            "telegram" => {
                if let Some(port) = section["port"].as_u64()
                    && cur["port"] != port
                {
                    changes.push(msg!(ctx, "port_54", cur["port"], port));
                }
                let adv = &section["advanced"];
                for (k, v) in fields(adv).filter(|(k, v)| cur["advanced"][k.as_str()] != **v) {
                    if TG_FLAGS.contains(&k.as_str()) {
                        changes.push(format!("{k}: {} → {v}", cur["advanced"][k]));
                    } else if k == "dc_redirects" {
                        let addresses = fields(v)
                            .map(|(dc, ip)| format!("{dc}→{}", text(ip)))
                            .collect::<Vec<_>>()
                            .join(", ");
                        confirm.push(msg!(ctx, "datacenter_addresses") + &addresses);
                    } else {
                        let names = if v.is_array() {
                            strings(v).join(", ")
                        } else {
                            text(v).to_owned()
                        };
                        confirm.push(msg!(ctx, "relay_domains", k, names));
                    }
                }
            }
            "winws" => {
                if let Some(strategy) = section["strategy"].as_str() {
                    if !strings(&known["strategies"]).contains(&strategy) {
                        skipped.push(msg!(ctx, "strategy_is_missing_from_this_version", strategy));
                    } else if cur["strategy"] != strategy {
                        let old = cur["strategy"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| msg!(ctx, "not_selected"));
                        changes.push(msg!(
                            ctx,
                            "strategy_selection_without_starting",
                            old,
                            strategy
                        ));
                    }
                }
                if fields(&section["game"]).any(|(k, v)| cur["game"][k] != *v) {
                    changes.push(msg!(
                        ctx,
                        "game_filter",
                        section["game"]["mode"].as_str().unwrap_or("—")
                    ));
                }
                if let Some(mode) = section["youtube_ws"].as_str()
                    && cur["youtube_ws"] != mode
                {
                    changes.push(format!("YouTube WS: {} → {mode}", text(&cur["youtube_ws"])));
                }
                if let Some(mode) = section["ipset"].as_str()
                    && cur["ipset"] != mode
                {
                    changes.push(format!("ipset: {} → {mode}", text(&cur["ipset"])));
                }
            }
            _ => unreachable!(),
        }
        needs_confirm |= !confirm.is_empty();
        out.push(json!({"id":sid,"title":ctx.tr(&format!("msg.share.section.{sid}")),
            "provider_dependent":sid=="winws","changes":changes,"confirm":confirm,"skipped":skipped}));
    }
    json!({"ok":p.error.is_none(),"error":p.error,"too_new":p.too_new,"app_version":p.app_version,
        "sections":out,"needs_confirm":needs_confirm,"unknown_sections":p.unknown_sections,
        "unknown_fields":p.unknown_fields,"invalid":p.invalid})
}

/// No shell or command lines from the document. Only normalized values reach
/// the same operations used by the desktop and CLI.
#[derive(Debug)]
enum Change {
    SaveList(String, String),
    Assign(Value),
    Select(String),
    Command(Vec<String>),
}

fn execute(ctx: &Context, before: &Value, change: Change) -> Result<Value> {
    let res = match change {
        // An external editor can race the backup. A merge must never replace
        // a newly created file or discard edits made after we read it.
        Change::SaveList(name, contents) => match before["lists"][&name].as_str() {
            Some(previous) => crate::lists::save_checked(ctx, &name, &contents, previous)?,
            None => crate::lists::save_new(ctx, &name, &contents)?,
        },
        Change::Assign(mapping) => {
            crate::hosts::restore_config(ctx, &json!({"assignments":mapping}))?
        }
        Change::Select(id) => {
            crate::winws::select_strategy(ctx, &id)?;
            Value::Null
        }
        Change::Command(args) => ctx.run(&args)?,
    };
    ensure!(
        items(&res["apply_errors"]).is_empty() && text(&res["apply_error"]).is_empty(),
        "{}",
        ctx.tr("msg.backup.apply_failed")
    );
    Ok(res)
}

fn add_provider(p: &Value, hosts: bool) -> Change {
    let mut cmd = vec![
        "providers".into(),
        "add".into(),
        text(&p["name"]).to_string(),
    ];
    cmd.extend(strings(&p["servers"]).into_iter().map(str::to_owned));
    if !items(&p["ipv6"]).is_empty() {
        cmd.extend(["--ipv6".into(), strings(&p["ipv6"]).join(",")]);
    }
    for k in ["doh", "dot"] {
        if let Some(v) = p[k].as_str().filter(|s| !s.is_empty()) {
            cmd.extend([format!("--{k}"), v.to_owned()]);
        }
    }
    if hosts {
        cmd.push("--unblock".into());
    }
    if p["filter"] == true {
        cmd.push("--filtering".into());
    }
    Change::Command(cmd)
}

fn apply(
    ctx: &Context,
    doc: &Value,
    chosen: &[&str],
    current: &Value,
    confirmed: bool,
    mut run: impl FnMut(Change) -> Result<Value>,
) -> Value {
    let mut result = json!({"applied":{},"skipped":{},"errors":[],"backup":null});
    let mut available: HashSet<_> = fields(&current["lists"])
        .map(|(name, _)| name.clone())
        .collect();
    // Lists precede their consumers. Each section can fail independently.
    for sid in ["lists", "dns", "hosts", "proxy", "telegram", "winws"] {
        if !chosen.contains(&sid) {
            continue;
        }
        let data = &doc[sid];
        let cur = &current[sid];
        let mut applied = Vec::new();
        let mut skipped = Vec::new();
        let step = (|| -> Result<()> {
            match sid {
                "lists" => {
                    for (name, v) in fields(&data["items"]) {
                        let (contents, message) = if let Some(old) = cur[name].as_str() {
                            let extra = additions(text(v), old);
                            if extra.is_empty() {
                                continue;
                            }
                            (
                                format!("{}\n{}\n", old.trim_end_matches('\n'), extra.join("\n")),
                                msg!(ctx, "added", name, extra.len()),
                            )
                        } else {
                            (text(v).to_string(), msg!(ctx, "created_list", name))
                        };
                        run(Change::SaveList(name.clone(), contents))?;
                        available.insert(name.clone());
                        applied.push(message);
                    }
                }
                "dns" | "hosts" => {
                    let mut ids: HashMap<_, _> = strings(&current["known"]["provider_ids"])
                        .into_iter()
                        .map(|s| (s, s.to_string()))
                        .collect();
                    for p in items(&data["providers"]) {
                        let name = text(&p["name"]);
                        let id = text(&p["id"]);
                        let key = if id.is_empty() { name } else { id };
                        if let Some(local) = items(&cur["providers"])
                            .iter()
                            .find(|m| same_provider(m, p))
                        {
                            ids.insert(key, text(&local["id"]).to_string());
                        } else if confirmed {
                            let added = run(add_provider(p, sid == "hosts"))?;
                            ids.insert(
                                key,
                                added["id"]
                                    .as_str()
                                    .context("Missing provider id")?
                                    .to_owned(),
                            );
                            applied.push(msg!(ctx, "added_provider", name));
                        } else {
                            // A foreign record using a built-in ID may never
                            // silently redirect its bindings to that local ID.
                            ids.remove(key);
                            skipped.push(msg!(
                                ctx,
                                "skipped_external_provider_confirmation_required",
                                name
                            ));
                        }
                    }
                    if sid == "hosts" {
                        let mut merged =
                            cur["assignments"].as_object().cloned().unwrap_or_default();
                        let mut changed = false;
                        for (pid, names) in fields(&data["assignments"]) {
                            let Some(target) = ids.get(pid.as_str()) else {
                                skipped.push(msg!(ctx, "assignment_to_unknown_provider", pid));
                                continue;
                            };
                            for name in strings(names) {
                                if !available.contains(name) {
                                    skipped.push(msg!(
                                        ctx,
                                        "list_is_missing_and_was_not_included_45",
                                        name
                                    ));
                                    continue;
                                }
                                for existing in merged.values_mut().filter_map(Value::as_array_mut)
                                {
                                    existing.retain(|n| n != name);
                                }
                                merged
                                    .entry(target.clone())
                                    .or_insert_with(|| json!([]))
                                    .as_array_mut()
                                    .context("Invalid assignment")?
                                    .push(json!(name));
                                changed = true;
                            }
                        }
                        if changed {
                            merged.retain(|_, v| *v == true || !items(v).is_empty());
                            run(Change::Assign(Value::Object(merged)))?;
                            applied.push(msg!(ctx, "list_assignments_updated"));
                        }
                    }
                }
                "proxy" | "winws" => {
                    if sid == "proxy"
                        && let Some(mode) = data["mode"].as_str()
                    {
                        run(Change::Command(vec![
                            "proxy".into(),
                            "mode".into(),
                            mode.into(),
                        ]))?;
                    }
                    if sid == "winws"
                        && let Some(id) = data["strategy"].as_str()
                    {
                        if strings(&current["known"]["strategies"]).contains(&id) {
                            run(Change::Select(id.into()))?;
                            applied.push(msg!(ctx, "selected_strategy_without_starting", id));
                        } else {
                            skipped.push(msg!(ctx, "strategy_is_missing_from_this_version", id));
                        }
                    }
                    if data.get("lists").is_some() {
                        let mut args = vec![sid.into(), "lists".into()];
                        for name in strings(&data["lists"]) {
                            if available.contains(name) {
                                args.push(name.to_owned());
                            } else {
                                skipped.push(msg!(
                                    ctx,
                                    "list_is_missing_and_was_not_included_45",
                                    name
                                ));
                            }
                        }
                        run(Change::Command(args))?;
                        if sid == "winws" {
                            applied.push(msg!(ctx, "dpi_bypass_lists"));
                        }
                    }
                    if sid == "proxy" {
                        if data.get("apps").is_some() {
                            let mut args = vec!["proxy".into(), "apps".into()];
                            args.extend(strings(&data["apps"]).into_iter().map(str::to_owned));
                            run(Change::Command(args))?;
                        }
                        if fields(data).next().is_some() {
                            applied.push(msg!(ctx, "proxy_mode_lists_and_applications"));
                        }
                    } else {
                        let game = &data["game"];
                        if let Some(mode) = game["mode"].as_str() {
                            let mut args = vec!["winws".into(), "game".into(), mode.into()];
                            for k in ["tcp", "udp"] {
                                if let Some(range) = game[k].as_str() {
                                    args.extend([format!("--{k}"), range.into()]);
                                }
                            }
                            run(Change::Command(args))?;
                            applied.push(msg!(ctx, "game_filter", mode));
                        }
                        if let Some(mode) = data["youtube_ws"].as_str() {
                            run(Change::Command(vec![
                                "winws".into(),
                                "youtube-ws".into(),
                                mode.into(),
                            ]))?;
                            applied.push(format!("YouTube WS: {mode}"));
                        }
                        if let Some(mode) = data["ipset"].as_str() {
                            run(Change::Command(vec![
                                "winws".into(),
                                "ipset".into(),
                                mode.into(),
                            ]))?;
                            applied.push(format!("ipset: {mode}"));
                        }
                    }
                }
                "telegram" => {
                    if let Some(port) = data["port"].as_u64() {
                        run(Change::Command(vec![
                            "tg".into(),
                            "config".into(),
                            "--port".into(),
                            port.to_string(),
                        ]))?;
                        applied.push(msg!(ctx, "port", port));
                    }
                    let mut args = vec!["tg".into(), "advanced".into()];
                    for (k, v) in fields(&data["advanced"]) {
                        if !confirmed && TG_SENSITIVE.contains(&k.as_str()) {
                            if cur["advanced"][k] != *v {
                                skipped.push(msg!(ctx, "confirmation_required", k));
                            }
                        } else {
                            args.push(format!("{k}={v}"));
                        }
                    }
                    if args.len() > 2 {
                        run(Change::Command(args))?;
                        applied.push(msg!(ctx, "advanced_settings"));
                    }
                }
                _ => unreachable!(),
            }
            Ok(())
        })();
        if !applied.is_empty() {
            result["applied"][sid] = json!(applied);
        }
        if !skipped.is_empty() {
            result["skipped"][sid] = json!(skipped);
        }
        if let Err(e) = step {
            let title = ctx.tr(&format!("msg.share.section.{sid}"));
            result["errors"]
                .as_array_mut()
                .unwrap()
                .push(json!(format!("{title}: {e}")));
        }
    }
    result
}

fn import(
    ctx: &Context,
    file: &str,
    selected: &[&str],
    confirmed: bool,
    preview_only: bool,
) -> Result<Value> {
    let source: Box<dyn Read> = if file == "-" {
        Box::new(std::io::stdin())
    } else {
        Box::new(std::fs::File::open(file)?)
    };
    let mut bytes = Vec::new();
    source
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    let parsed = parse(ctx, &bytes, crate::VERSION);
    if parsed.error.is_some() {
        return Ok(preview(ctx, &parsed, &Value::Null));
    }
    let chosen: Vec<_> = SECTIONS
        .into_iter()
        .filter(|sid| {
            parsed.sections.get(*sid).is_some() && (preview_only || selected.contains(sid))
        })
        .collect();
    let state = current(ctx, &chosen)?;
    if preview_only {
        return Ok(preview(ctx, &parsed, &state));
    }
    let names = if chosen.contains(&"lists") {
        fields(&parsed.sections["lists"]["items"])
            .map(|(k, _)| k.as_str())
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    if names.is_empty() && chosen.iter().all(|sid| *sid == "lists") {
        return Ok(json!({"applied":{},"skipped":{},"errors":[],"backup":null}));
    }
    let id = match super::snapshot(ctx, &chosen, &names, "import") {
        Ok(id) => id,
        Err(e) => {
            return Ok(
                json!({"applied":{},"skipped":{},"errors":[msg!(ctx,"could_not_create_a_file_snapshot",e)],"backup":null}),
            );
        }
    };
    let mut result = super::suspend_auto(|| {
        apply(
            ctx,
            &parsed.sections,
            &chosen,
            &state,
            confirmed,
            |change| execute(ctx, &state, change),
        )
    });
    result["backup"] = json!(ctx.data.join("backups").join(id).to_string_lossy());
    Ok(result)
}

/// The legacy API may request an explicit list subset, while CLI exports
/// normally include just the lists referenced by other selected sections.
pub(crate) fn export_text(
    ctx: &Context,
    sections: &[&str],
    list_names: Option<&[&str]>,
) -> Result<String> {
    let selected = if sections.is_empty() {
        &SECTIONS[..5]
    } else {
        sections
    };
    ensure!(
        selected.iter().all(|sid| SECTIONS.contains(sid)),
        "--sections {}",
        SECTIONS.join(",")
    );
    let state = current(ctx, selected)?;
    let mut doc = export(&state, selected, crate::VERSION, list_names);
    for sid in ["dns", "hosts"] {
        if let Some(section) = doc["sections"].get_mut(sid)
            && let Some(providers) = section["providers"].as_array_mut()
        {
            for provider in providers {
                crate::providers::redact(ctx, provider);
            }
        }
    }
    let text = serde_json::to_string_pretty(&doc)?;
    ensure!(
        text.len() <= MAX_BYTES,
        "{}",
        msg!(ctx, "the_file_is_too_large_for_a_chimera_configuratio")
    );
    Ok(text)
}

pub(super) fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    let action = args.get(1).context("config")?.as_str();
    let mut path = None;
    let mut confirmed = false;
    let mut selected = SECTIONS[..5].to_vec();
    let mut args = args.iter().skip(2).map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--confirm" if action == "import" => confirmed = true,
            "--file" if action == "export" && path.is_none() => {
                path = Some(args.next().context("--file")?)
            }
            "--sections" if action != "import-preview" => {
                let s = args.next().context("--sections")?;
                selected = s
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                ensure!(
                    !selected.is_empty() && selected.iter().all(|s| SECTIONS.contains(s)),
                    "--sections {}",
                    SECTIONS.join(",")
                );
            }
            name if !name.starts_with("--") && action != "export" && path.is_none() => {
                path = Some(name)
            }
            _ => bail!("config {action} --help"),
        }
    }
    match action {
        "export" => {
            let text = export_text(ctx, &selected, None)?;
            if let Some(path) = path {
                crate::atomic_write(std::path::Path::new(path), text.as_bytes())?;
                Ok(json!({"file":path}))
            } else {
                Ok(json!({"config":text}))
            }
        }
        "import" | "import-preview" => import(
            ctx,
            path.context("config import <file>")?,
            &selected,
            confirmed,
            action == "import-preview",
        ),
        _ => bail!("config --help"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    fn ctx() -> Context {
        Context::new(Default::default())
    }
    fn sender() -> Value {
        json!({
            "lists":{"chat":"chat.example\nmedia.example\n","games":"game.example\n","unused":"unused.example\n"},
            "proxy":{"mode":"split","lists":["chat"],"apps":["Client.exe"],"link":"private","subscription":"private","servers":["private"]},
            "hosts":{"providers":[{"id":"mine","name":"Custom","servers":["192.0.2.1"],"key":"private"}],
                "assignments":{"mine":["chat"],"example":["games"],"local-source":true}},
            "dns":{"providers":[{"id":"other","name":"Other","doh":"https://dns.example/query"}]},
            "telegram":{"port":1444,"host":"private","secret":"private","advanced":{"disable_secure":false,
                "cfproxy_worker_domains":["relay.example"],"dc_redirects":{"2":"192.0.2.2"},"extra":"private"}},
            "winws":{"strategy":"general","lists":["chat"],"game":{"mode":"udp","udp":"1024-65535"},"ipset":"none"}
        })
    }
    fn receiver() -> Value {
        json!({"known":{"provider_ids":["example"],"strategies":["general"]},
            "lists":{"chat":"chat.example\nlocal.example\n"},
            "hosts":{"assignments":{"example":["chat"],"local-source":true}}})
    }
    fn parsed() -> Parsed {
        let doc = export(&sender(), &SECTIONS, "1.0.0", None);
        parse(&ctx(), doc.to_string().as_bytes(), "1.0.0")
    }
    #[test]
    fn only_selected_and_referenced_values_are_shared() {
        let doc = export(&sender(), &SECTIONS[..5], "1.0.0", None);
        assert!(doc["sections"].get("winws").is_none());
        assert_eq!(doc["min_app_version"], "1.0.0");
        let s = doc.to_string();
        assert!(!s.contains("private") && !s.contains("unused") && !s.contains("local-source"));
        assert_eq!(fields(&doc["sections"]["lists"]["items"]).count(), 2);
        let explicit = export(&sender(), &["lists"], "dev", Some(&["unused"]));
        assert!(explicit["min_app_version"].is_null());
        assert_eq!(
            explicit["sections"]["lists"]["items"],
            json!({"unused":"unused.example\n"})
        );
        let p = parsed();
        assert!(p.error.is_none() && p.invalid.is_empty() && p.unknown_fields.is_empty());
        assert_eq!(p.sections["proxy"]["mode"], "split");
        assert_eq!(p.sections["winws"]["strategy"], "general");
    }

    #[test]
    fn rejects_garbage_unreadable_versions_and_oversize() {
        for s in [
            "",
            "[]",
            "wrong",
            r#"{"schema":true}"#,
            r#"{"schema":"1"}"#,
            r#"{"schema":0}"#,
        ] {
            let p = parse(&ctx(), s.as_bytes(), "1.0.0");
            assert!(p.error.is_some() && p.sections.is_null());
            assert_eq!(preview(&ctx(), &p, &receiver())["ok"], false);
        }
        let v = br#"{"schema":1,"min_app_version":"2.0.0"}"#;
        assert!(parse(&ctx(), v, "1.0.0").too_new);
        assert!(!parse(&ctx(), v, "dev").too_new);
        assert!(parse(&ctx(), br#"{"schema":2}"#, "dev").too_new);
        assert!(
            parse(&ctx(), &vec![b' '; MAX_BYTES + 1], "dev")
                .error
                .is_some()
        );
    }

    #[test]
    fn drops_unsafe_input_and_reports_unknown_fields() {
        let raw = json!({"schema":1,"sections":{"unknown":true,
            "lists":{"items":{"../evil":"bad","NUL":"no","good":"ok.example\n# привет\nnot valid\n192.0.2.0/24\n<script>\n"}},
            "proxy":{"mode":"bad","lists":"games","apps":["../evil.exe","OK.exe",4],"other":true},
            "dns":{"providers":[{"name":"ok","servers":["192.0.2.3"]},{"name":"bad","servers":["x"]},
                {"name":"file","doh":"file:///not-allowed"},{"name":"empty"}]},
            "telegram":{"port":false,"advanced":{"disable_secure":"yes","dc_redirects":{"2":"bad","9":"192.0.2.1"},"secret":"no"}},
            "winws":{"strategy":"../escaped","ipset":"bad","game":{"udp":"6000-5000","tcp":"80, 443"}}}});
        let p = parse(&ctx(), raw.to_string().as_bytes(), "dev");
        assert!(!p.invalid.is_empty());
        assert_eq!(p.unknown_sections, ["unknown"]);
        assert_eq!(p.unknown_fields["proxy"], ["other"]);
        assert_eq!(p.unknown_fields["telegram"], ["advanced.secret"]);
        assert_eq!(
            p.sections["lists"]["items"],
            json!({"good":"ok.example\n# привет\n192.0.2.0/24\n"})
        );
        assert_eq!(p.sections["proxy"], json!({"apps":["OK.exe"]}));
        assert_eq!(items(&p.sections["dns"]["providers"]).len(), 1);
        assert_eq!(
            p.sections["telegram"],
            json!({"advanced":{"dc_redirects":{}}})
        );
        assert_eq!(p.sections["winws"], json!({"game":{"tcp":"80,443"}}));
        assert!(validate_section("proxy", &raw["sections"]["proxy"]).is_err());
    }

    #[test]
    fn preview_shows_merges_foreign_servers_and_missing_references() {
        let mut p = parsed();
        p.sections["winws"]["strategy"] = json!("absent");
        p.sections["hosts"]["assignments"]["missing"] = json!(["chat"]);
        let preview = preview(&ctx(), &p, &receiver());
        let section = |id: &str| {
            items(&preview["sections"])
                .iter()
                .find(|s| s["id"] == id)
                .unwrap()
        };
        assert_eq!(preview["ok"], true);
        assert_eq!(preview["needs_confirm"], true);
        assert!(
            section("lists")["changes"]
                .to_string()
                .contains("добавится 1")
        );
        assert!(
            section("telegram")["confirm"]
                .to_string()
                .contains("relay.example")
        );
        assert!(section("hosts")["skipped"].to_string().contains("missing"));
        assert!(section("winws")["skipped"].to_string().contains("absent"));
        assert_eq!(section("winws")["provider_dependent"], true);
        assert!(!items(&section("dns")["confirm"]).is_empty());
    }

    #[test]
    fn unconfirmed_import_refuses_foreign_endpoints_but_continues_after_failure() {
        let mut calls = Vec::new();
        let reply = apply(
            &ctx(),
            &parsed().sections,
            &SECTIONS,
            &receiver(),
            false,
            |change| {
                if let Change::Command(args) = change {
                    assert_ne!(args[0], "providers");
                    assert!(!args.iter().any(|a| a.starts_with("dc_redirects=")
                        || a.starts_with("cfproxy_worker_domains=")));
                    if args[0] == "proxy" {
                        bail!("mock failure");
                    }
                    calls.push(args);
                }
                Ok(Value::Null)
            },
        );
        assert!(
            calls
                .iter()
                .any(|args| args.contains(&"disable_secure=false".into()))
        );
        assert!(reply["errors"].to_string().contains("mock failure"));
        for k in ["hosts", "dns", "telegram"] {
            assert!(!items(&reply["skipped"][k]).is_empty());
        }
    }

    #[test]
    fn confirmed_import_remaps_ids_merges_lists_and_does_not_start_modules() {
        let mut calls = Vec::new();
        let reply = apply(
            &ctx(),
            &parsed().sections,
            &SECTIONS,
            &receiver(),
            true,
            |change| {
                calls.push(change);
                Ok(json!({"id":"new-id"}))
            },
        );
        assert_eq!(reply["errors"], json!([]));
        assert!(
            matches!(&calls[0],Change::SaveList(n,c) if n=="chat" && c=="chat.example\nlocal.example\nmedia.example\n")
        );
        assert!(calls.iter().any(|op|matches!(op,Change::Assign(v) if *v==json!({"local-source":true,"new-id":["chat"],"example":["games"]}))));
        assert!(
            calls
                .iter()
                .any(|op| matches!(op,Change::Select(s) if s=="general"))
        );
        assert!(
            !calls
                .iter()
                .any(|op| matches!(op,Change::Command(args) if args[1]=="start"))
        );
    }

    #[test]
    fn preview_removes_credentials_from_invalid_fields_and_dns_queries() {
        let doc = json!({"schema":1,"sections":{
            "dns":{"providers":[{"name":"Resolver","doh":"https://dns.example/query?key=private-marker"}]},
            "proxy":{"mode":"https://invalid.example/private-marker","lists":["bad\u{1b}[12m"]},
            "telegram":{"advanced":{"fake_tls_domain":"https://invalid.example/private-marker"}}
        }});
        let p = parse(&ctx(), doc.to_string().as_bytes(), "dev");
        let report = preview(&ctx(), &p, &receiver()).to_string();
        assert!(report.contains("dns.example"));
        assert!(!report.contains("private-marker"));
        assert!(!report.contains("\\u001b"));
        assert!(
            p.sections["telegram"]["advanced"]
                .get("fake_tls_domain")
                .is_none()
        );
    }

    #[test]
    fn native_app_names_are_valid_for_local_snapshots() {
        let s = json!({"mode":"split","lists":[],"apps":["client"]});
        assert_eq!(validate_section("proxy", &s).is_ok(), !cfg!(windows));
        assert!(validate_section("proxy", &json!({"apps":["../client"]})).is_err());
    }

    #[test]
    fn backup_failure_aborts_import_before_any_write() -> Result<()> {
        let dir = tempdir()?;
        let ctx = Context::new(dir.path().to_owned());
        std::fs::create_dir_all(&ctx.data)?;
        std::fs::write(ctx.data.join("backups"), "occupied")?;
        let path = dir.path().join("input.chimera");
        crate::write_json(
            &path,
            &json!({"schema":1,"sections":{"lists":{"items":{"example":"example.test"}}}}),
        )?;
        let result = run(
            &ctx,
            &["config".into(), "import".into(), path.display().to_string()],
        )?;
        assert!(!items(&result["errors"]).is_empty());
        assert!(result["backup"].is_null());
        assert!(!ctx.root.join("lists/example.txt").exists());
        Ok(())
    }

    #[test]
    fn import_routes_confirmed_providers_and_telegram_settings_through_dispatch() -> Result<()> {
        let dir = tempdir()?;
        let ctx = Context::new(dir.path().to_owned());
        let path = dir.path().join("share.chimera");
        crate::write_json(
            &path,
            &json!({"schema":1,"sections":{
                "dns":{"providers":[{"id":"test","name":"Test","doh":"https://dns.example/query?profile=private-marker"}]},
                "telegram":{"port":1444,"advanced":{"fake_tls_domain":"relay.example","disable_secure":true}}
            }}),
        )?;
        let mut args = vec!["config".into(), "import".into(), path.display().to_string()];
        let first = ctx.run(&args)?;
        assert_eq!(first["errors"], json!([]));
        assert!(!items(&first["skipped"]["dns"]).is_empty());
        let tg = super::super::backup::capture_state(&ctx, "telegram")?;
        assert_eq!(tg["port"], 1444);
        assert_eq!(tg["disable_secure"], true);
        assert_eq!(tg["fake_tls_domain"], "");
        args.push("--confirm".into());
        for _ in 0..2 {
            let result = ctx.run(&args)?;
            assert_eq!(result["errors"], json!([]));
        }
        let tg = super::super::backup::capture_state(&ctx, "telegram")?;
        assert_eq!(tg["fake_tls_domain"], "relay.example");
        let providers = super::super::backup::capture_state(&ctx, "dns")?;
        assert_eq!(items(&providers).len(), 1);
        let output = export_text(&ctx, &["dns", "telegram"], None)?;
        assert!(output.contains("dns.example"));
        assert!(!output.contains("private-marker"));
        assert_eq!(items(&super::super::backup::list(&ctx)?).len(), 3);
        Ok(())
    }

    #[test]
    fn late_creation_and_edits_preserve_local_list() -> Result<()> {
        let dir = tempdir()?;
        let ctx = Context::new(dir.path().to_owned());
        std::fs::create_dir(dir.path().join("lists"))?;
        let path = dir.path().join("lists/demo.txt");
        std::fs::write(&path, "new-local.test\n")?;
        for before in [
            json!({"lists":{}}),
            json!({"lists":{"demo":"old-local.test\n"}}),
        ] {
            assert!(
                execute(
                    &ctx,
                    &before,
                    Change::SaveList("demo".into(), "imported.test\n".into())
                )
                .is_err()
            );
            assert_eq!(std::fs::read_to_string(&path)?, "new-local.test\n");
        }
        Ok(())
    }

    #[test]
    fn legacy_exports_explicit_subset_and_cli_defaults_to_portable_sections() -> Result<()> {
        let dir = tempdir()?;
        let ctx = Context::new(dir.path().to_owned());
        std::fs::create_dir(dir.path().join("lists"))?;
        std::fs::write(dir.path().join("lists/demo.txt"), "example.test\n")?;
        std::fs::write(dir.path().join("lists/other.txt"), "other.test\n")?;
        crate::write_json(
            &ctx.data.join("proxy.json"),
            &json!({"lists":["other"],"subscription":"private-marker"}),
        )?;
        let explicit = export_text(&ctx, &["lists"], Some(&["demo"]))?;
        let doc: Value = serde_json::from_str(&explicit)?;
        assert_eq!(
            doc["sections"]["lists"]["items"],
            json!({"demo":"example.test\n"})
        );
        let response = run(&ctx, &["config".into(), "export".into()])?;
        let portable = text(&response["config"]);
        assert!(!portable.contains("private-marker"));
        let doc: Value = serde_json::from_str(portable)?;
        assert_eq!(
            doc["sections"]["lists"]["items"],
            json!({"other":"other.test\n"})
        );
        assert!(doc["sections"].get("winws").is_none());
        let file = dir.path().join("only-proxy.chimera");
        run(
            &ctx,
            &[
                "config".into(),
                "export".into(),
                "--sections".into(),
                "proxy".into(),
                "--file".into(),
                file.display().to_string(),
            ],
        )?;
        let written: Value = serde_json::from_slice(&std::fs::read(file)?)?;
        assert_eq!(
            written["sections"],
            json!({"proxy":doc["sections"]["proxy"]})
        );
        Ok(())
    }

    #[test]
    fn preview_has_no_writes_and_list_import_creates_undo_snapshot() -> Result<()> {
        let dir = tempdir()?;
        let ctx = Context::new(dir.path().to_owned());
        let path = dir.path().join("shared.chimera");
        crate::write_json(
            &path,
            &json!({"schema":1,"sections":{
            "lists":{"items":{"test":"safe.example\n"}},
            "winws":{"game":{"mode":"all"}}}}),
        )?;
        let mut args = vec![
            "config".into(),
            "import-preview".into(),
            path.display().to_string(),
        ];
        assert_eq!(run(&ctx, &args)?["ok"], true);
        assert!(!dir.path().join("lists/test.txt").exists());
        args[1] = "import".into();
        let result = run(&ctx, &args)?;
        assert_eq!(result["errors"], json!([]));
        assert!(std::path::Path::new(text(&result["backup"])).is_dir());
        assert_eq!(
            std::fs::read_to_string(ctx.root.join("lists/test.txt"))?,
            "safe.example\n"
        );
        assert!(result["applied"].get("winws").is_none());
        Ok(())
    }
}
