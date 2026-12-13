//! Local evaluation only. Never resolve a supplied target, even to determine
//! whether the private-address exception would apply.
use super::{Context, Result, Value, bail, ensure, items, json, mask, state, text};
use crate::lists;
use regex::Regex;
use std::{collections::BTreeSet, net::IpAddr, path::Path, sync::LazyLock};

fn bad_input(v: &str, limit: usize) -> bool {
    static NON_PRINTING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{C}").unwrap());
    v.chars().count() > limit || NON_PRINTING.is_match(v)
}

fn normalize(raw: &str) -> Option<(String, Option<IpAddr>)> {
    if bad_input(raw, 2048) {
        return None;
    }
    let v = raw.trim();
    let host = if let Some((scheme, rest)) = v.split_once("://") {
        if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
            return None;
        }
        let authority = rest.split(['/', '?', '#']).next()?;
        if authority.contains(['@', '\\', '%']) {
            return None;
        }
        let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
            let (literal, tail) = inner.split_once(']')?;
            literal.parse::<std::net::Ipv6Addr>().ok()?;
            (
                literal,
                if tail.is_empty() {
                    None
                } else {
                    Some(tail.strip_prefix(':')?)
                },
            )
        } else {
            authority
                .split_once(':')
                .map_or((authority, None), |(host, port)| (host, Some(port)))
        };
        if let Some(port) = port
            && (!port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().ok()? == 0)
        {
            return None;
        }
        host
    } else if let Some(inner) = v.strip_prefix('[') {
        let ip = inner.strip_suffix(']')?;
        ip.parse::<std::net::Ipv6Addr>().ok()?;
        ip
    } else {
        v
    };
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some((ip.to_string(), Some(ip)));
    }
    let name = idna::domain_to_ascii(host.trim_end_matches('.'))
        .ok()?
        .to_ascii_lowercase();
    if name.len() > 253 || name.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    if !name.split('.').all(|label| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    }) {
        return None;
    }
    Some((name, None))
}

fn non_public(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    ip.is_loopback()
        || ip.is_multicast()
        || ip.is_unspecified()
        || match ip {
            IpAddr::V4(v) => v.is_private() || v.is_link_local(),
            IpAddr::V6(v) => v.is_unique_local() || v.is_unicast_link_local(),
        }
}

pub(super) fn host_lines(contents: &str) -> impl Iterator<Item = (usize, bool, Vec<&str>)> {
    let mut own = false;
    contents.lines().enumerate().filter_map(move |(n, raw)| {
        match raw.trim() {
            "# >>> chimera-hosts >>>" => own = true,
            "# <<< chimera-hosts <<<" => own = false,
            _ => {}
        }
        let words = raw
            .split('#')
            .next()?
            .split_whitespace()
            .collect::<Vec<_>>();
        (words.len() > 1).then_some((n + 1, own, words))
    })
}

fn host_entries(path: &Path, target: &str, enabled: bool, warnings: &mut Vec<Value>) -> Vec<Value> {
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                warnings.push(json!({"code":"hosts_unreadable"}));
            }
            return vec![];
        }
    };
    let mut entries = vec![];
    let mut ours = BTreeSet::new();
    let mut others = BTreeSet::new();
    for (line, own, words) in host_lines(&String::from_utf8_lossy(&data)) {
        if !words[1..]
            .iter()
            .any(|name| name.trim_end_matches('.').eq_ignore_ascii_case(target))
        {
            continue;
        }
        let Ok(ip) = words[0].parse::<IpAddr>() else {
            continue;
        };
        if own {
            ours.insert(ip);
        } else {
            others.insert(ip);
        }
        entries.push(
            json!({"ip":ip.to_string(),"line":line,"source":if own{"chimera"}else{"system"}}),
        );
    }
    if !ours.is_empty() {
        if !others.is_empty() && others != ours {
            warnings.push(json!({"code":"hosts_conflict"}));
        }
        if !enabled {
            warnings.push(json!({"code":"hosts_leftover"}));
        }
    }
    entries
}

fn names(value: &Value) -> BTreeSet<&str> {
    items(value).iter().filter_map(Value::as_str).collect()
}

struct Rules<'a> {
    proxy: &'a Value,
    dpi: &'a Value,
    hosts: &'a Value,
    path: &'a Path,
}

impl Rules<'_> {
    fn explain(
        &self,
        ctx: &Context,
        target: &str,
        ip: Option<IpAddr>,
        app: Option<&str>,
    ) -> Result<Value> {
        let proxy = names(&self.proxy["lists"]);
        let direct = names(&self.proxy["direct_lists"]);
        let dpi = names(&self.dpi["lists"]);
        let assignments = self.hosts["assignments"].as_object();
        let mut selected = lists::available_lists(ctx)?
            .into_iter()
            .collect::<BTreeSet<_>>();
        for group in [&proxy, &direct, &dpi] {
            selected.extend(group.iter().map(|name| name.to_string()));
        }
        for (_, values) in assignments.into_iter().flatten() {
            selected.extend(names(values).into_iter().map(str::to_owned));
        }
        let mut matches = vec![];
        let mut warnings = vec![];
        let mut dpi_hits = BTreeSet::new();
        for name in selected {
            let Ok(body) = lists::read_raw(ctx, &name) else {
                warnings.push(json!({"code":"list_unreadable","detail":mask(&name)}));
                continue;
            };
            for (index, line) in body.lines().enumerate() {
                let raw = line.split('#').next().unwrap_or("").trim();
                if raw.is_empty() {
                    continue;
                }
                let normalized = lists::normalize_entry(raw);
                let net = lists::as_network(&normalized);
                let exact = ip.is_none() && target == normalized;
                let hit = match (ip, net) {
                    (Some(address), Some(n)) => n.contains(&address),
                    (None, None) => {
                        exact
                            || (!normalized.is_empty()
                                && target
                                    .strip_suffix(&normalized)
                                    .is_some_and(|s| s.ends_with('.')))
                    }
                    _ => false,
                };
                if !hit {
                    continue;
                }
                let providers = assignments
                    .into_iter()
                    .flatten()
                    .filter(|(_, lists)| exact && names(lists).contains(name.as_str()))
                    .map(|(key, _)| mask(key))
                    .collect::<Vec<_>>();
                let is_dpi = dpi.contains(name.as_str());
                if is_dpi {
                    dpi_hits.insert(name.clone());
                }
                // Pasted URLs can carry login information or session tokens.
                let entry = if raw.contains(['@', '?'])
                    || (raw.contains('/') && lists::as_network(raw).is_none())
                {
                    normalized
                } else {
                    mask(raw)
                };
                matches.push(json!({"name":name,"line":index+1,"entry":entry,"exact":exact,
                    "kind":if net.is_some(){"network"}else{"domain"},
                    "dpi":is_dpi,"proxy":proxy.contains(name.as_str()),"direct":direct.contains(name.as_str()),
                    "hosts":providers,"pac_supported":net.is_none_or(|n|n.addr().is_ipv4()||n.prefix_len()==128)}));
            }
        }
        let mode = match text(&self.proxy["mode"]) {
            "tun" => "tun",
            "split" => "split",
            _ => "pac",
        };
        let apps = names(&self.proxy["apps"]);
        let app_selected = app.is_some_and(|a| apps.contains(a));
        let in_proxy = matches.iter().any(|m| m["proxy"] == true);
        let supported = matches
            .iter()
            .any(|m| m["proxy"] == true && m["pac_supported"] == true);
        let direct_match = matches.iter().any(|m| m["direct"] == true);
        let (configured, rule) =
            if mode != "pac" && ip.is_some_and(|a| a.is_ipv6()) && self.proxy["tun_ipv6"] == true {
                ("direct", "tun_ipv6")
            } else if mode != "pac" && ip.is_some_and(non_public) {
                ("direct", "local")
            } else if direct_match {
                ("direct", "direct_list")
            } else if mode == "tun" {
                ("proxy", "all")
            } else if mode == "split" && app_selected {
                ("proxy", "app")
            } else if in_proxy && (mode != "pac" || supported) {
                ("proxy", "list")
            } else if in_proxy {
                ("direct", "pac_ipv6")
            } else {
                ("direct", "default")
            };
        if mode == "pac" {
            warnings.push(json!({"code":"pac"}));
            if in_proxy && !supported {
                warnings.push(json!({"code":"pac_ipv6"}));
            }
        } else if ip.is_none() {
            warnings.push(json!({"code":"dns_unknown"}));
        }
        if mode == "split" && !apps.is_empty() {
            if let Some(application) = app {
                if !app_selected
                    && apps
                        .iter()
                        .any(|name| name.to_lowercase() == application.to_lowercase())
                {
                    warnings.push(json!({"code":"app_case"}));
                }
            } else {
                warnings.push(json!({"code":"app_unknown"}));
            }
        }
        let running = self.proxy["running"] == true;
        let external = self.proxy["external"] == true;
        let (outbound, reason) = if !running {
            ("direct", "stopped")
        } else if external {
            ("unknown", "external")
        } else {
            (configured, rule)
        };
        let external_dpi = self.dpi["external"] == true;
        warnings.push(json!({"code":if external_dpi {"external_dpi"}else{"dpi_scope"}}));
        let enabled = self.hosts["enabled"] != false;
        let entries = if ip.is_none() {
            host_entries(self.path, target, enabled, &mut warnings)
        } else {
            vec![]
        };
        Ok(
            json!({"target":target,"kind":if ip.is_some(){"ip"}else{"domain"},"app":app,
            "network_probed":false,"matches":matches,"warnings":warnings,
            "proxy":{"running":running,"external":external,"mode":mode,"outbound":outbound,"reason":reason,
                      "configured_outbound":configured,"configured_reason":rule},
            "dpi":{"running":self.dpi["running"]==true,"external":external_dpi,"strategy":self.dpi["current"],"lists":dpi_hits},
            "hosts":{"enabled":enabled,"applied":self.hosts["applied"]==true,"entries":entries}}),
        )
    }
}

pub(super) fn parse<'a>(
    ctx: &Context,
    args: &'a [String],
) -> Result<(String, Option<IpAddr>, Option<&'a str>)> {
    let (target, app) = match args {
        [target] => (target, None),
        [target, flag, name] if flag == "--app" => {
            ensure!(
                !bad_input(name, 260) && !name.contains(['/', '\\']),
                "{}",
                ctx.tr("err.route.app")
            );
            (target, Some(name.trim()).filter(|s| !s.is_empty()))
        }
        _ => bail!("{}", ctx.tr("err.route.target")),
    };
    let Some((target, ip)) = normalize(target) else {
        bail!("{}", ctx.tr("err.route.target"));
    };
    Ok((target, ip, app))
}

pub(super) fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    let (target, ip, app) = parse(ctx, args)?;
    Rules {
        proxy: &state(ctx, "proxy")?,
        // The dashboard enumerates full strategies and loads every selected
        // list. Read the core state instead to report broken lists individually.
        dpi: &crate::winws::capture(ctx)?,
        hosts: &state(ctx, "hosts")?,
        path: &crate::hosts::hosts_path(),
    }
    .explain(ctx, &target, ip, app)
}

pub(super) fn render(ctx: &Context, report: &Value) -> String {
    let tr = |s: &str| ctx.tr(&format!("msg.route.{s}"));
    let word = |namespace: &str, key: &Value| {
        if key == "direct_list" {
            return if ctx.lang == "ru" {
                "совпадение со списком «Всегда напрямую»"
            } else {
                "matches an Always direct list"
            }
            .to_owned();
        }
        tr(&format!("{namespace}.{}", text(key)))
    };
    let p = &report["proxy"];
    let dpi = &report["dpi"];
    let mut lines = vec![
        tr("target").replace("{target}", text(&report["target"])),
        tr("proxy")
            .replace("{outbound}", &word("outbound", &p["outbound"]))
            .replace("{mode}", text(&p["mode"])),
        tr("reason_line").replace("{reason}", &word("reason", &p["reason"])),
    ];
    if matches!(text(&p["reason"]), "stopped" | "external") {
        lines.push(
            tr("configured")
                .replace("{outbound}", &word("outbound", &p["configured_outbound"]))
                .replace("{reason}", &word("reason", &p["configured_reason"])),
        );
    }
    if let Some(name) = report["app"].as_str() {
        lines.push(tr("app").replace("{app}", name));
    }
    let lists = items(&dpi["lists"])
        .iter()
        .map(text)
        .collect::<Vec<_>>()
        .join(", ");
    lines.push(
        tr("dpi")
            .replace(
                "{state}",
                &tr(if dpi["running"] == true {
                    "running"
                } else {
                    "stopped"
                }),
            )
            .replace("{strategy}", dpi["strategy"].as_str().unwrap_or("—"))
            .replace("{lists}", if lists.is_empty() { "—" } else { &lists }),
    );
    lines.extend([String::new(), tr("matches")]);
    for m in items(&report["matches"]) {
        let mut tools = vec![];
        if m["dpi"] == true {
            tools.push("DPI".to_owned());
        }
        if m["proxy"] == true {
            tools.push("Proxy".to_owned());
        }
        if m["direct"] == true {
            tools.push(tr("outbound.direct"));
        }
        for provider in items(&m["hosts"]) {
            tools.push(format!("Hosts: {}", text(provider)));
        }
        if tools.is_empty() {
            tools.push("—".to_owned());
        }
        lines.push(format!(
            "  {}:{}  {} → {}",
            text(&m["name"]),
            m["line"],
            text(&m["entry"]),
            tools.join(", ")
        ));
    }
    if items(&report["matches"]).is_empty() {
        lines.push(format!("  {}", tr("no_matches")));
    }
    lines.extend([String::new(), tr("hosts")]);
    for entry in items(&report["hosts"]["entries"]) {
        let source = tr(if entry["source"] == "chimera" {
            "hosts_own"
        } else {
            "hosts_other"
        });
        lines.push(format!(
            "  {}  {source} · {}",
            text(&entry["ip"]),
            entry["line"]
        ));
    }
    if items(&report["hosts"]["entries"]).is_empty() {
        lines.push(format!("  {}", tr("no_hosts")));
    }
    lines.extend([String::new(), tr("notes")]);
    for warning in items(&report["warnings"]) {
        let detail = warning["detail"]
            .as_str()
            .map(|s| format!(": {s}"))
            .unwrap_or_default();
        lines.push(format!("  {}{detail}", word("warning", &warning["code"])));
    }
    lines.push(format!("  {}", tr("local_only")));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn target_validation_does_not_echo_input() {
        for (raw, expected) in [
            ("ExAMPle.com.", "example.com"),
            ("https://пример.рф:443/p?q=private", "xn--e1afmkfd.xn--p1ai"),
            ("[2001:DB8::1]", "2001:db8::1"),
            ("https://[::1]:443/path", "::1"),
        ] {
            assert_eq!(normalize(raw).unwrap().0, expected);
        }
        for raw in [
            "",
            "*.a.com",
            "a..b",
            "bad/name",
            "example.com:443",
            "https://test:private@example.com",
            "vless://private@example.com",
            "https://example.net:65536",
            "https://example.net:0",
            "https://example.net:bad",
            "999.999.999.999",
            "1.2.3",
            "example.com\n",
            "example.com\u{202e}",
            "fe80::1%eth0",
            "https://[::1]@example.com",
        ] {
            assert!(normalize(raw).is_none());
        }
        let ctx = Context::new(".".into());
        let err = run(&ctx, &["vless://private@example.com".into()]).unwrap_err();
        assert!(!err.to_string().contains("private"));
    }

    fn fixture() -> (tempfile::TempDir, Context) {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::new(dir.path().to_owned());
        let lists = ctx.root.join("lists");
        fs::create_dir(&lists).unwrap();
        fs::write(
            lists.join("service.txt"),
            "# service\n.Example.COM\n203.0.113.0/24\n2001:db8::/32\n",
        )
        .unwrap();
        fs::write(
            lists.join("extra.txt"),
            "api.example.com # exact\nhttps://site.test/?ticket=private\n",
        )
        .unwrap();
        fs::write(ctx.root.join("hosts"),"127.0.0.1 localhost\n203.0.113.2 example.com alias.test\n# >>> chimera-hosts >>>\n203.0.113.3 example.com\n# <<< chimera-hosts <<<\n").unwrap();
        (dir, ctx)
    }
    fn explain(ctx: &Context, target: &str, app: Option<&str>, proxy: &Value) -> Value {
        let (target, ip) = normalize(target).unwrap();
        Rules {
            proxy,
            dpi: &json!({"running":true,"current":"general","lists":["service"]}),
            hosts: &json!({"enabled":false,"assignments":{"test":["service","extra"]}}),
            path: &ctx.root.join("hosts"),
        }
        .explain(ctx, &target, ip, app)
        .unwrap()
    }
    fn warned(res: &Value, code: &str) -> bool {
        items(&res["warnings"]).iter().any(|w| w["code"] == code)
    }
    #[test]
    fn exact_hosts_suffix_matching_and_source_lines() {
        let (_dir, mut ctx) = fixture();
        let p = json!({"mode":"pac","lists":["service","missing"],"running":true,"link":"private"});
        let report = explain(&ctx, "api.example.com", None, &p);
        assert_eq!(report["network_probed"], false);
        assert_eq!(report["proxy"]["reason"], "list");
        assert_eq!(report["matches"][0]["hosts"], json!(["test"]));
        assert_eq!(report["matches"][1]["hosts"], json!([]));
        assert_eq!(report["matches"][1]["line"], 2);
        assert_eq!(report["matches"][1]["entry"], ".Example.COM");
        assert!(warned(&report, "list_unreadable"));
        assert!(items(&explain(&ctx, "badexample.com", None, &p)["matches"]).is_empty());
        assert!(
            !explain(&ctx, "https://site.test/p?secret=private", None, &p)
                .to_string()
                .contains("private")
        );
        let report = explain(&ctx, "example.com", None, &p);
        assert!(warned(&report, "hosts_conflict") && warned(&report, "hosts_leftover"));
        assert_eq!(report["hosts"]["entries"][0]["line"], 2);
        assert_eq!(report["hosts"]["entries"][1]["source"], "chimera");
        let ru = render(&ctx, &report);
        assert!(ru.contains("Причина:") && ru.contains("service:2") && ru.contains("блок Chimera"));
        ctx.lang = "en".into();
        let en = render(&ctx, &report);
        assert!(en.contains("Reason:") && en.contains("Chimera block"));
    }
    #[test]
    fn tun_and_pac_precedence() {
        let (_dir, ctx) = fixture();
        let mut p =
            json!({"mode":"split","lists":["service"],"apps":["Discord.exe"],"running":true});
        for target in [
            "10.1.1.1",
            "172.31.0.1",
            "192.168.1.1",
            "127.0.0.1",
            "169.254.1.3",
            "::1",
            "::ffff:10.1.1.1",
            "fc00::1",
            "fe80::2",
            "ff02::1",
        ] {
            assert_eq!(
                explain(&ctx, target, Some("Discord.exe"), &p)["proxy"]["reason"],
                "local"
            );
        }
        let res = explain(&ctx, "unlisted.test", Some("discord.exe"), &p);
        assert!(warned(&res, "app_case") && warned(&res, "dns_unknown"));
        assert_eq!(
            explain(&ctx, "unlisted.test", Some("Discord.exe"), &p)["proxy"]["reason"],
            "app"
        );
        p["direct_lists"] = json!(["extra"]);
        assert_eq!(
            explain(&ctx, "api.example.com", Some("Discord.exe"), &p)["proxy"]["reason"],
            "direct_list"
        );
        p["mode"] = json!("tun");
        for target in ["100.64.0.1", "192.0.2.1", "203.0.113.1", "2001:db8::2"] {
            assert_eq!(explain(&ctx, target, None, &p)["proxy"]["reason"], "all");
        }
        p["tun_ipv6"] = json!(true);
        assert_eq!(
            explain(&ctx, "2001:db8::2", None, &p)["proxy"]["reason"],
            "tun_ipv6"
        );
        p["mode"] = json!("pac");
        let report = explain(&ctx, "2001:db8::2", None, &p);
        assert!(warned(&report, "pac_ipv6"));
        assert_eq!(report["proxy"]["outbound"], "direct");
        assert_eq!(
            explain(&ctx, "203.0.113.1", None, &p)["proxy"]["reason"],
            "list"
        );
        p["running"] = json!(false);
        let stopped = explain(&ctx, "203.0.113.1", None, &p);
        assert_eq!(stopped["proxy"]["configured_outbound"], "proxy");
        assert_eq!(stopped["proxy"]["reason"], "stopped");
        p["running"] = json!(true);
        p["external"] = json!(true);
        assert_eq!(
            explain(&ctx, "203.0.113.1", None, &p)["proxy"]["reason"],
            "external"
        );
    }
}
