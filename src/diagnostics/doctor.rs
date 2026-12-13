//! Collect local facts separately from evaluation. A failing source does not
//! prevent the other checks from running.
use super::{Context, Value, items, json, mask, state, text};

fn port_busy(module: &Value, field: &str) -> bool {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener};
    let Some(port) = module[field].as_u64().and_then(|p| u16::try_from(p).ok()) else {
        return false;
    };
    if module["running"] == true || port == 0 {
        return false;
    }
    // Never connect to a configured remote host or perform a name lookup.
    let addr = match text(&module["host"]).parse::<IpAddr>() {
        Ok(IpAddr::V6(_)) => IpAddr::V6(Ipv6Addr::LOCALHOST),
        _ => IpAddr::V4(Ipv4Addr::LOCALHOST),
    };
    TcpListener::bind((addr, port)).is_err_and(|e| e.kind() == std::io::ErrorKind::AddrInUse)
}

#[cfg(windows)]
fn system_proxy(ctx: &Context) -> Option<Value> {
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        .ok()?;
    Some(json!({
        "our_pac":crate::proxy::pac_url(ctx).ok(),
        "autoconfig":key.get_value::<String,_>("AutoConfigURL").ok(),
        "server":key.get_value::<String,_>("ProxyServer").ok(),
        "enabled":key.get_value::<u32,_>("ProxyEnable").unwrap_or(0)!=0
    }))
}

#[cfg(not(windows))]
fn system_proxy(ctx: &Context) -> Option<Value> {
    let mode = crate::proxy::system_proxy_mode()?;
    Some(json!({
        "our_pac":crate::proxy::pac_url(ctx).ok(),
        "autoconfig":if mode=="auto"{crate::proxy::system_pac_url()}else{None},
        "enabled":mode=="manual","server":if ctx.lang=="ru"{"(ручная настройка)"}else{"(manual configuration)"}
    }))
}

fn foreign_youtube_hosts(contents: &str) -> Vec<String> {
    let domains = ["youtube.com", "youtu.be", "googlevideo.com", "ytimg.com"].map(String::from);
    super::route::host_lines(contents)
        .filter_map(|(_, ours, words)| {
            if ours
                || !words
                    .iter()
                    .skip(1)
                    .any(|s| crate::lists::covered_by(s, &domains))
            {
                return None;
            }
            Some(words.join(" "))
        })
        .collect()
}

pub(super) fn run(ctx: &Context) -> Value {
    let winws = state(ctx, "winws").unwrap_or_default();
    let proxy = state(ctx, "proxy").unwrap_or_default();
    let tg = state(ctx, "tg").unwrap_or_default();
    let engine = match (winws["engine"] == "zapret1", cfg!(windows)) {
        (true, true) => "zapret1/winws.exe",
        (false, true) => "zapret2/winws2.exe",
        (true, false) => "zapret1/nfqws",
        (false, false) => "zapret2/nfqws2",
    };
    let os = if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else {
        "Linux"
    };
    let engine = if cfg!(target_os = "macos") {
        "zapret1/utunws"
    } else {
        engine
    };
    let fact = json!({
        "admin":crate::is_admin(),
        "app_version":env!("CARGO_PKG_VERSION"),
        "os":format!("{os} {} {}",sysinfo::System::os_version().unwrap_or_default(),std::env::consts::ARCH),
        "winws_exe":ctx.root.join("bin").join(engine).is_file(),
        "ports":{"proxy":port_busy(&proxy,"socks_port"),"tg":port_busy(&tg,"port")},
        "versions":crate::components::run(ctx,&["sources".into(),"versions".into()]).ok(),
        "system_proxy":system_proxy(ctx),
        "hosts_youtube":std::fs::read(crate::hosts::hosts_path()).ok()
            .map(|bytes|foreign_youtube_hosts(&String::from_utf8_lossy(&bytes))),
        "service":crate::system::service_status(ctx).ok(),
        "winws":winws,"proxy":proxy,"tg":tg
    });
    evaluate(ctx, &fact)
}

fn format(ctx: &Context, key: &str, params: &Value) -> String {
    let mut line = ctx.tr(key);
    if line == key {
        return String::new();
    }
    if let Some(map) = params.as_object() {
        for (k, v) in map {
            let val = if let Some(s) = v.as_str() {
                s.to_owned()
            } else {
                v.to_string()
            };
            line = line.replace(&format!("{{{k}}}"), &val);
        }
    }
    line
}

fn evaluate(ctx: &Context, f: &Value) -> Value {
    let mut checks = vec![];
    let (w, p, t) = (&f["winws"], &f["proxy"], &f["tg"]);
    let mac = text(&f["os"]).starts_with("macOS");
    let linux = mac || text(&f["os"]).starts_with("Linux");
    let mut add = |id: &str, status: &str, reason: &str, mut params: Value| {
        let category = if matches!(id, "port_tg" | "port_proxy") {
            "port"
        } else {
            id
        };
        let code = format!("doctor.{category}.{reason}");
        for v in params.as_object_mut().unwrap().values_mut() {
            if let Some(s) = v.as_str() {
                *v = json!(mask(s));
            }
        }
        let adapt = |mut s: String| {
            if linux {
                s = s
                    .replace(r"C:\Windows\System32\drivers\etc\hosts", "/etc/hosts")
                    .replace("Windows proxy", "system proxy")
                    .replace("прокси Windows", "прокси системы");
            }
            if matches!(id, "zapret_bundle" | "foreign_winws") {
                let name = match (linux, w["engine"] == "zapret1") {
                    (true, true) => "nfqws",
                    (true, false) => "nfqws2",
                    (false, true) => "winws",
                    (false, false) => "winws2",
                };
                s = s.replace("winws2", if mac { "utunws" } else { name });
                if w["engine"] == "zapret1" {
                    s = s.replace("components install winws`", "components install winws1`");
                }
            }
            mask(&s)
        };
        checks.push(json!({"id":id,"status":status,"code":code,
            "title":adapt(ctx.tr(&format!("doctor.{id}.title"))),
            "message":adapt(format(ctx,&format!("{code}.message"),&params)),
            "hint":adapt(format(ctx,&format!("{code}.hint"),&params)),
            "params":params
        }));
    };
    let (severity, reason) = match f["admin"].as_bool() {
        Some(true) => ("ok", "ok"),
        Some(false) => ("warn", "warn"),
        None => ("warn", "missing"),
    };
    add("admin", severity, reason, json!({}));
    if let Some(installed) = f["winws_exe"].as_bool() {
        let code = if installed { "ok" } else { "fail" };
        add("zapret_bundle", code, code, json!({}));
    }
    if !linux {
        let (severity, reason) = match text(&w["windivert"]) {
            _ if w.is_null() => ("warn", "missing"),
            "RUNNING" => ("ok", "running"),
            _ if w["running"] == true => ("fail", "fail"),
            "STOPPED" => ("ok", "stopped"),
            _ => ("ok", "absent"),
        };
        add("windivert", severity, reason, json!({}));
    }
    for (id, m) in [("foreign_winws", w), ("foreign_singbox", p)] {
        if m.is_object() {
            let code = if m["external"] == true { "warn" } else { "ok" };
            add(id, code, code, json!({}));
        }
    }
    for (group, m, port) in [("proxy", p, &p["socks_port"]), ("tg", t, &t["port"])] {
        if port.is_null() {
            continue;
        }
        let (severity, reason) = if m["running"] == true {
            ("ok", "ours")
        } else if f["ports"][group] == true {
            ("fail", "busy")
        } else {
            ("ok", "free")
        };
        add(
            &format!("port_{group}"),
            severity,
            reason,
            json!({"port":port}),
        );
    }
    if p.is_object() {
        if p["core"]["present"] == true {
            add(
                "singbox_core",
                "ok",
                "ok",
                json!({"version":p["core"]["version"].as_str().unwrap_or("?")}),
            );
        } else {
            add("singbox_core", "warn", "warn", json!({}));
        }
    }
    if let Some(rows) = f["versions"].as_array() {
        let versions = rows
            .iter()
            .filter_map(|row| {
                let version = row["version"]
                    .as_str()
                    .or_else(|| row["current"].as_str())?;
                (!version.is_empty()).then(|| format!("{} {version}", text(&row["name"])))
            })
            .collect::<Vec<_>>()
            .join(", ");
        if versions.is_empty() {
            add("versions", "ok", "unknown", json!({}));
        } else {
            add("versions", "ok", "list", json!({"list":versions}));
        }
    } else {
        add("versions", "warn", "missing", json!({}));
    }
    let system = &f["system_proxy"];
    let pac = text(&system["autoconfig"]);
    let ours = !pac.is_empty() && pac == text(&system["our_pac"]);
    if system.is_null() {
        add("system_proxy", "warn", "missing", json!({}));
    } else if ours && p["running"] != true {
        add("system_proxy", "warn", "stale_pac", json!({}));
    } else if !pac.is_empty() && !ours {
        add("system_proxy", "warn", "foreign_pac", json!({"pac":pac}));
    } else if system["enabled"] == true && !text(&system["server"]).is_empty() {
        add(
            "system_proxy",
            "warn",
            "enabled",
            json!({"server":system["server"]}),
        );
    } else {
        add("system_proxy", "ok", "ok", json!({}));
    }
    if let Some(lines) = f["hosts_youtube"].as_array() {
        if lines.is_empty() {
            add("hosts_youtube", "ok", "ok", json!({}));
        } else {
            let lines = lines
                .iter()
                .take(3)
                .map(text)
                .collect::<Vec<_>>()
                .join("; ");
            add("hosts_youtube", "warn", "found", json!({"lines":lines}));
        }
    }
    let service = &f["service"];
    if service.is_object() {
        let reason = if service["running"] == true {
            "running"
        } else if service["installed"] == true {
            "installed"
        } else {
            "absent"
        };
        add("service", "ok", reason, json!({}));
    }
    add(
        "app",
        "ok",
        "ok",
        json!({"version":f["app_version"].as_str().unwrap_or("?"),
        "os":f["os"].as_str().unwrap_or(&ctx.tr("doctor.app.unknown_os"))}),
    );
    let mut summary = json!({});
    for level in ["ok", "warn", "fail"] {
        summary[level] = json!(checks.iter().filter(|v| v["status"] == level).count());
    }
    json!({"summary":summary,"checks":checks,"generated_at":f["generated_at"].as_i64().unwrap_or_else(||jiff::Timestamp::now().as_second())})
}

pub(super) fn render(ctx: &Context, result: &Value, markdown: bool) -> String {
    let summary = &result["summary"];
    let mut lines = Vec::new();
    if markdown {
        lines.extend([
            ctx.tr("doctor.report.title"),
            String::new(),
            format(ctx, "doctor.report.total", summary),
            String::new(),
        ]);
    }
    for check in items(&result["checks"]) {
        let (icon, label) = match text(&check["status"]) {
            "ok" => ("✅", "ok  "),
            "warn" => ("⚠️", "warn"),
            _ => ("❌", "FAIL"),
        };
        let (title, message, hint) = (
            text(&check["title"]),
            text(&check["message"]),
            text(&check["hint"]),
        );
        if markdown {
            lines.push(format!("- {icon} **{title}**: {message}"));
        } else {
            lines.push(format!("[{label}] {title}: {message}"));
        }
        if check["status"] != "ok" && !hint.is_empty() {
            if markdown {
                lines.push(format!(
                    "  - {}",
                    ctx.tr("doctor.report.hint").replace("{hint}", hint)
                ));
            } else {
                lines.push(format!("       {hint}"));
            }
        }
    }
    if markdown {
        lines.push(String::new());
    } else {
        lines.push(format(ctx, "cli.doctor.summary", summary));
    }
    mask(&lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn healthy() -> Value {
        json!({"os":"Windows 11","admin":true,"winws_exe":true,"winws":{"windivert":"STOPPED"},
            "proxy":{"socks_port":2080,"core":{"present":true,"version":"1.0"}},
            "tg":{"port":1443},"versions":[{"name":"zapret","current":"1.3"}],"system_proxy":{},
            "hosts_youtube":[],"service":{"installed":true},"generated_at":123})
    }
    fn check<'a>(result: &'a Value, id: &str) -> &'a Value {
        items(&result["checks"])
            .iter()
            .find(|r| r["id"] == id)
            .unwrap()
    }
    #[test]
    fn healthy_system_and_busy_ports() {
        let ctx = Context::new(".".into());
        let mut f = healthy();
        let healthy = evaluate(&ctx, &f);
        assert_eq!(healthy["generated_at"], 123);
        assert_eq!(healthy["summary"], json!({"ok":13,"warn":0,"fail":0}));
        assert!(text(&check(&healthy, "versions")["message"]).contains("zapret 1.3"));
        f["ports"] = json!({"proxy":true,"tg":true});
        f["winws"]["running"] = json!(true);
        let busy = evaluate(&ctx, &f);
        assert_eq!(busy["summary"]["fail"], 3);
        assert_eq!(check(&busy, "windivert")["status"], "fail");
        f["proxy"]["running"] = json!(true);
        f["tg"]["running"] = json!(true);
        f["os"] = json!("Linux");
        let linux = evaluate(&ctx, &f);
        assert_eq!(linux["summary"]["fail"], 0);
        assert!(
            !items(&linux["checks"])
                .iter()
                .any(|r| r["id"] == "windivert")
        );
    }
    #[test]
    fn warnings_and_redaction_in_both_formats() {
        let mut ctx = Context::new(".".into());
        let mut f = healthy();
        f["versions"] = json!([{"name":"test","version":"vless://private@server"}]);
        f["winws_exe"] = json!(false);
        f["admin"] = json!(false);
        f["system_proxy"] = json!({"autoconfig":"file:///mine","our_pac":"file:///mine"});
        for lang in ["ru", "en"] {
            ctx.lang = lang.to_owned();
            let res = evaluate(&ctx, &f);
            assert_eq!(check(&res, "system_proxy")["status"], "warn");
            assert_eq!(res["summary"]["warn"], 2);
            assert!(!res.to_string().contains("private"));
            let report = render(&ctx, &res, true);
            assert!(report.starts_with("### ") && report.ends_with('\n'));
            assert!(report.contains("❌") && report.contains("⚠️") && report.contains("***"));
            assert!(!render(&ctx, &res, false).contains("private"));
        }
    }
    #[test]
    fn hosts_ignore_own_block_and_match_aliases() {
        let data = "1.2.3.4 alias m.youtube.com # abc\n# >>> chimera-hosts >>>\n1.2.3.4 ytimg.com\n# <<< chimera-hosts <<<\n1.2.3.4 notyoutube.com";
        assert_eq!(
            foreign_youtube_hosts(data),
            vec!["1.2.3.4 alias m.youtube.com"]
        );
    }
}
