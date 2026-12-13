//! Local diagnostics shared by the CLI and the native UI.
mod doctor;
mod route;
mod shutdown;

use crate::Context;
use anyhow::{Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::LazyLock;

/// Reports can be pasted into public issues. Redact even if the caller asked
/// for secrets elsewhere. Also remove terminal control characters in log lines.
pub fn mask(text: &str) -> String {
    // Match schemes generically. New subscription formats must not silently
    // become public in diagnostics when the proxy parser gains support.
    static LINKS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)\b([a-z][a-z0-9+.\-]*://)[^\s\x60'"<>]+"#).unwrap());
    static SECRETS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"(?i)(\b(?:secret|token|password|passwd|authorization|access_token|private_key|uuid|api[_-]?key)"#,
            r#"\b['"]?[ \t]*[:=][ \t]*(?:(?:Bearer|Basic)[ \t]+)?)"#,
            r#"(?:"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|[^\s<>,;&}]+)"#
        )).unwrap()
    });
    static CREDS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"[^\s'":/@=;]+:[^\s'"@;]+@([^\s@;]+)"#).unwrap());
    let plain = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect::<String>();
    let safe = LINKS.replace_all(&plain, "${1}***");
    let safe = SECRETS.replace_all(&safe, "${1}***");
    CREDS.replace_all(&safe, "***@${1}").into_owned()
}

fn items(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

fn state(ctx: &Context, group: &str) -> Result<Value> {
    let args = [group.to_owned(), "state".to_owned()];
    match group {
        "winws" => crate::winws::run(ctx, &args),
        "proxy" => crate::proxy::run(ctx, &args),
        "tg" => crate::tg::run(ctx, &args),
        "hosts" => crate::hosts::run(ctx, &args),
        _ => bail!("Unknown module"),
    }
}

pub(crate) fn app_info(ctx: &Context) -> Value {
    json!({
        "admin":crate::is_admin(), "version":env!("CARGO_PKG_VERSION"),
        "service_running":crate::system::service_status(ctx).ok().and_then(|v|v["running"].as_bool()),
        "frozen":true,"flavor":if cfg!(feature="desktop"){"desktop"}else{"cli"},
        "window_pids":if crate::host::WINDOW_DRAWN.load(std::sync::atomic::Ordering::Acquire){vec![std::process::id()]}else{vec![]},
        "ui_backends":if cfg!(feature="desktop"){vec!["tauri","headless"]}else{vec!["headless"]}
    })
}

fn status(ctx: &Context) -> Value {
    let mut result = json!({"app":app_info(ctx)});
    for group in ["winws", "proxy", "tg", "hosts"] {
        let mut data = state(ctx, group).unwrap_or_else(|e| json!({"error":mask(&e.to_string())}));
        if group == "winws"
            && let Some(map) = data.as_object_mut()
        {
            map.remove("strategies");
        }
        result[group] = data;
    }
    result
}

fn status_lines(ctx: &Context, data: &Value) -> String {
    let admin = if data["app"]["admin"] == true {
        "cli.val.yes"
    } else {
        "cli.val.no"
    };
    let mut lines = vec![
        ctx.tr("cli.status.app")
            .replace("{version}", text(&data["app"]["version"]))
            .replace("{admin}", &ctx.tr(admin)),
    ];
    for module in ["winws", "proxy", "tg"] {
        let state = &data[module];
        let running = if state["running"] == true {
            "cli.status.running"
        } else {
            "cli.status.stopped"
        };
        let mut line = ctx
            .tr(&format!("cli.status.{module}"))
            .replace("{state}", &ctx.tr(running));
        if let Some(name) = state["current"].as_str() {
            line.push_str(&ctx.tr("cli.status.strategy").replace("{strategy}", name));
        }
        if let Some(mode) = state["mode"].as_str() {
            line.push_str(&ctx.tr("cli.status.mode").replace("{mode}", mode));
        }
        lines.push(line);
    }
    let h = &data["hosts"];
    let mut line = ctx.tr(if h["applied"] == true {
        "cli.status.hosts_on"
    } else {
        "cli.status.hosts_off"
    });
    if let Some(count) = h["count"].as_u64() {
        line.push_str(&ctx.trn("cli.status.hosts_count", count as usize));
    }
    lines.push(line);
    for module in ["winws", "proxy", "tg", "hosts"] {
        if let Some(e) = data[module]["error"].as_str().filter(|e| !e.is_empty()) {
            lines.push(
                ctx.tr("cli.status.error")
                    .replace("{name}", module)
                    .replace("{error}", &mask(e)),
            );
        }
    }
    lines.join("\n")
}

/// Read backwards in chunks, so a short tail never loads the entire log.
/// If a line exceeds the safety cap, discard that line rather than printing
/// a fragment that may no longer have its original secret marker.
fn tail(path: &Path, count: usize) -> Result<Vec<String>> {
    const CAP: usize = 8 * 1024 * 1024;
    let metadata = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    ensure!(metadata.is_file(), "Invalid log file");
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = opts.open(path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "Invalid log file");
    let len = meta.len();
    let mut pos = len;
    let mut chunks = Vec::new();
    let mut breaks = 0;
    while pos > 0 && breaks <= count && len - pos < CAP as u64 {
        let n = pos.min(8192) as usize;
        pos -= n as u64;
        file.seek(SeekFrom::Start(pos))?;
        let mut buf = vec![0; n];
        file.read_exact(&mut buf)?;
        breaks += buf.iter().filter(|&&b| b == b'\n').count();
        chunks.push(buf);
    }
    chunks.reverse();
    let bytes = chunks.concat();
    let body = String::from_utf8_lossy(&bytes);
    let whole = if pos > 0 {
        body.split_once('\n').map(|(_, tail)| tail).unwrap_or("")
    } else {
        &body
    };
    let mut lines = whole
        .lines()
        .rev()
        .take(count)
        .map(mask)
        .collect::<Vec<_>>();
    lines.reverse();
    Ok(lines)
}

fn log_options(args: &[String]) -> Result<(&str, &str, usize)> {
    let mut module = None;
    let mut count = 40;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--tail" || a.starts_with("--tail=") {
            let count_arg = a
                .strip_prefix("--tail=")
                .or_else(|| it.next().map(String::as_str));
            count = count_arg.unwrap_or("").parse::<usize>().unwrap_or(0);
            ensure!((1..=100_000).contains(&count), "--tail 1..100000");
        } else {
            ensure!(module.is_none(), "logs <winws|proxy|tg> [--tail N]");
            module = Some(a.as_str());
        }
    }
    let (module, filename) = match module {
        Some("winws") => ("winws", "winws.log"),
        Some("proxy") => ("proxy", "proxy.log"),
        Some("tg") => ("tg", "tgproxy.log"),
        _ => bail!("logs <winws|proxy|tg> [--tail N]"),
    };
    Ok((module, filename, count))
}

fn logs(ctx: &Context, args: &[String]) -> Result<Value> {
    let (module, filename, count) = log_options(args)?;
    let dir = ctx.data.join("logs");
    ensure!(!dir.is_symlink(), "Invalid log directory");
    let path = dir.join(filename);
    Ok(json!({"module":module,"file":path,"lines":tail(&path,count)?}))
}

/// Check locally before connecting to the resident process, even if it is offline.
pub fn validate(ctx: &Context, args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("explain") => route::parse(ctx, &args[1..]).map(drop),
        Some("logs") => log_options(&args[1..]).map(drop),
        _ => Ok(()),
    }
}

pub fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    match args.first().map(String::as_str) {
        Some("status") if args.len() == 1 => Ok(status(ctx)),
        Some("panic") if args.len() == 1 => Ok(shutdown::panic_all(ctx)),
        Some("logs") => logs(ctx, &args[1..]),
        Some("doctor") if args.len() == 1 || (args.len() == 2 && args[1] == "--report") => {
            let res = doctor::run(ctx);
            if args.len() == 2 {
                Ok(json!({"report":doctor::render(ctx,&res,true)}))
            } else {
                Ok(res)
            }
        }
        Some("explain") => route::run(ctx, &args[1..]),
        _ => bail!("status | panic | doctor [--report] | logs | explain"),
    }
}

pub fn render(ctx: &Context, group: &str, data: &Value) -> String {
    match group {
        "status" => status_lines(ctx, data),
        "logs" if items(&data["lines"]).is_empty() => ctx.tr("cli.logs.empty"),
        "logs" => items(&data["lines"])
            .iter()
            .map(text)
            .collect::<Vec<_>>()
            .join("\n"),
        "explain" => route::render(ctx, data),
        "doctor" => data["report"]
            .as_str()
            .map(|s| s.trim_end().to_owned())
            .unwrap_or_else(|| doctor::render(ctx, data, false)),
        "panic" => items(&data["steps"])
            .iter()
            .map(|s| {
                let step = text(&s["step"]);
                if s["ok"] == true {
                    format!("[ok] {step}")
                } else {
                    format!("[FAIL] {step} · {}", text(&s["error"]))
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn report_and_logs_mask_credentials() {
        for s in [
            "trojan://not-public@test.invalid",
            "naive+quic://not-public@test.invalid",
            "socks5h://not-public@test.invalid",
            "HTTPS://example.org/not-public?p=hello",
            "secret=not-public",
            "Authorization: Bearer not-public",
            "Authorization: Basic not-public",
            r#"{"password":"part not-public"}"#,
            "token='not-public! not-public'",
            "password=not-public; token=not-public",
            r#"{"password":"not-public"}"#,
            "user:not-public@test.invalid",
            "tg://proxy?secret=not-public",
        ] {
            assert!(!mask(s).contains("not-public"));
            assert!(mask(s).contains("***"));
        }
        assert_eq!(mask("порт 2080 занят"), "порт 2080 занят");
    }
    #[test]
    fn report_state_and_error_of_each_module_in_both_languages() {
        let data = json!({"app":{"version":"1.0","admin":false},"winws":{"running":true,"current":"test-case"},
            "tg":{"running":false},"proxy":{"running":true,"mode":"pac"},
            "hosts":{"applied":true,"count":23,"error":"Not readable"}});
        let mut ctx = Context::new(".".into());
        for lang in ["ru", "en"] {
            ctx.lang = lang.to_owned();
            let lines = render(&ctx, "status", &data);
            assert!(lines.contains("1.0") && lines.contains("test-case") && lines.contains("pac"));
            assert!(lines.contains("23") && lines.contains("Not readable"));
            assert!(!lines.contains('{'));
        }
    }

    #[test]
    fn logs_tail_crlf_partial_line_and_invalid_utf8() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = Context::new(temp.path().to_owned());
        let dir = ctx.data.join("logs");
        std::fs::create_dir_all(&dir).unwrap();
        let mut data = vec![b'a'; 17000];
        data.extend_from_slice(b"\nabc\r\ndef\xff\r\nsecret=private");
        std::fs::write(dir.join("tgproxy.log"), data).unwrap();
        let args = ["tg", "--tail", "2"].map(String::from);
        assert_eq!(
            logs(&ctx, &args).unwrap()["lines"],
            json!(["def�", "secret=***"])
        );
        assert!(logs(&ctx, &["../private".into()]).is_err());
        assert!(logs(&ctx, &["tg".into(), "--tail=-1".into()]).is_err());
        assert_eq!(logs(&ctx, &["proxy".into()]).unwrap()["lines"], json!([]));
    }
}
