//! Text and machine-readable interfaces to the same application commands.
mod output;
mod usage;

use crate::{Action, Context, diagnostics, docs, host, ipc, resolve};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::io::{self, Write};
use std::path::PathBuf;

pub fn local_only(args: &[String]) -> bool {
    matches!(
        args.first().map(String::as_str),
        Some(
            "start"
                | "stop"
                | "restart"
                | "tui"
                | "service"
                | "autostart"
                | "path"
                | "discord"
                | "agent-info"
                | "docs"
                | "version"
        )
    )
}

#[derive(Debug)]
struct NotRunning;
impl std::fmt::Display for NotRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cli.err.not_running")
    }
}
impl std::error::Error for NotRunning {}

pub fn execute(ctx: &Context, args: &[String]) -> Result<Value> {
    let (a, args) = resolve(args)?;
    if !local_only(&args) {
        if let Some(data) = ipc::request(ctx, &args)? {
            return Ok(data);
        }
        if !a.offline {
            return Err(NotRunning.into());
        }
        if a.group == "lists" {
            return crate::lists::run_offline(ctx, &args);
        }
    }
    ctx.run(&args)
}

fn nonempty(v: &Value) -> bool {
    match v {
        Value::Array(a) => !a.is_empty(),
        Value::String(s) => !s.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_u64() != Some(0),
        Value::Null => false,
    }
}
pub fn succeeded(a: &Action, d: &Value) -> bool {
    if nonempty(&d["apply_errors"]) || nonempty(&d["apply_error"]) {
        return false;
    }
    match (a.group.as_str(), a.name.as_str()) {
        ("lists", "validate") => d["lists"]
            .as_array()
            .is_some_and(|reports| reports.iter().all(|v| v["ok"] == true)),
        ("doctor", _) => !nonempty(&d["summary"]["fail"]),
        ("panic", _) => !nonempty(&d["failed"]),
        ("config", "verify") => d["saved"] == true,
        ("config", "verified") => !nonempty(&d["error"]),
        ("config", "compare" | "restore-preview" | "import-preview") => d["ok"] == true,
        ("config", "import" | "restore") => {
            d["ok"] != false && !nonempty(&d["errors"]) && !nonempty(&d["rollback_errors"])
        }
        ("components", "install" | "update") => {
            !nonempty(&d["restart_error"])
                && !d
                    .as_array()
                    .is_some_and(|a| a.iter().any(|e| nonempty(&e["restart_error"])))
        }
        ("update", "check") => !nonempty(&d["error"]),
        ("data", "update") => !nonempty(&d["restart_error"]),
        ("fix", "check") => {
            d["offline"] != true
                && !d["services"]
                    .as_array()
                    .is_some_and(|s| s.iter().any(|v| v["ok"] == false))
        }
        ("fix", "run") if d["active"]["report"]["benchmark"] == true => {
            d["active"]["phase"] == "done"
                && d["active"]["report"]["steps"][0]["tried"]
                    .as_u64()
                    .unwrap_or(0)
                    > 0
        }
        ("fix", "run") => {
            d["active"]["phase"] == "done"
                && !d["active"]["report"]["services"]
                    .as_array()
                    .is_some_and(|s| s.iter().any(|v| v["after"]["ok"] == false))
        }
        ("winws", "strategy-check") => d["ok"] != false,
        _ => true,
    }
}

pub(crate) fn human(ctx: &Context, a: &Action, args: &[String], d: &Value) -> String {
    match (a.group.as_str(), a.name.as_str()) {
        ("agent-info" | "docs", _) => docs::render(ctx, args, d),
        ("doctor" | "status" | "logs" | "explain" | "panic", _) => {
            diagnostics::render(ctx, &a.group, d)
        }
        ("version", _) => ctx
            .tr("cli.version")
            .replace("{version}", crate::VERSION)
            .replace("{protocol}", &crate::PROTOCOL.to_string()),
        ("service" | "autostart" | "discord" | "path", _) => crate::system::render(ctx, args, d),
        ("proxy", name) => crate::proxy::render(ctx, name, d),
        ("tg", "link") => d["link"].as_str().unwrap_or_default().to_owned(),
        ("winws" | "tg" | "trial" | "dns" | "providers", action) => {
            output::render(ctx, &a.group, action, d)
        }
        ("config" | "lang", _) => crate::config::render(ctx, args, d),
        ("components" | "sources", _) => crate::components::render(ctx, args, d),
        ("update" | "data", _) => crate::update::render(ctx, &a.group, &a.name, d),
        ("lists", _) => crate::lists::render(ctx, args, d),
        ("hosts", _) => crate::hosts::render(ctx, args, d),
        ("fix", name) => crate::fix::render(ctx, name, d),
        ("check", _) => crate::check::render(ctx, d),
        ("start", _) => ctx.tr(if d["started"] == true {
            "cli.msg.started"
        } else {
            "cli.msg.already_running"
        }),
        ("stop", _) => ctx.tr("cli.msg.stopped"),
        ("restart", _) => ctx.tr("cli.msg.started"),
        ("tui", _) => String::new(),
        _ => match d {
            Value::Null => ctx.tr("cli.done"),
            Value::String(s) => s.clone(),
            _ => serde_json::to_string_pretty(d).unwrap_or_default(),
        },
    }
}

fn emit(line: &str, err: bool) {
    if line.is_empty() {
        return;
    }
    let line: String = line
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    if err {
        let _ = writeln!(io::stderr().lock(), "{line}");
    } else {
        let _ = writeln!(io::stdout().lock(), "{line}");
    }
}

fn fail(ctx: &Context, as_json: bool, command: &str, code: i32, err: anyhow::Error) -> i32 {
    let key = err.to_string();
    let message = diagnostics::mask(&ctx.tr(&key));
    if as_json {
        let kind = match code {
            2 => "usage",
            3 => "not_running",
            _ => "error",
        };
        let mut info = json!({"code":kind,"message":message});
        if (key.starts_with("cli.") || key.starts_with("err."))
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_'))
        {
            info["key"] = json!(key);
            info["params"] = json!({});
        }
        emit(
            &json!({"schema":1,"ok":false,"command":command,"error":info}).to_string(),
            false,
        );
    } else {
        emit(&message, true);
    }
    code
}

fn valid_lang(s: &str) -> bool {
    matches!(s, "ru" | "en")
}

fn parse_globals(ctx: &mut Context, raw: Vec<String>) -> Result<Vec<String>> {
    let mut args = vec![];
    let mut words = raw.into_iter();
    let mut lang = None;
    while let Some(word) = words.next() {
        match word.as_str() {
            "--json" => (),
            "--show-secrets" => ctx.show_secrets = true,
            "--root" => {
                ctx.root = PathBuf::from(
                    words
                        .next()
                        .filter(|v| !v.is_empty() && !v.starts_with("--") && v != "-h")
                        .ok_or_else(|| anyhow::anyhow!("--root <directory>"))?,
                )
            }
            "--lang" => {
                lang = Some(
                    words
                        .next()
                        .ok_or_else(|| anyhow::anyhow!("--lang ru|en"))?,
                )
            }
            _ if word.starts_with("--lang=") => lang = Some(word[7..].to_string()),
            _ if word.starts_with("--root=") && word.len() > 7 => {
                ctx.root = PathBuf::from(&word[7..])
            }
            _ => args.push(word),
        }
    }
    ctx.root = std::path::absolute(&ctx.root)?;
    ctx.data = match std::env::var_os("CHIMERA_DATA").filter(|p| !p.is_empty()) {
        Some(dir) => std::path::absolute(dir)?,
        None => ctx.root.join("data"),
    };
    if lang.as_ref().is_some_and(|s| !valid_lang(s)) {
        bail!("--lang ru|en")
    }
    ctx.lang = lang
        .or_else(|| std::env::var("CHIMERA_LANG").ok().filter(|s| valid_lang(s)))
        .or_else(|| {
            crate::read_json(&ctx.root.join("config.json"), Value::Null).ok()?["lang"]
                .as_str()
                .filter(|s| valid_lang(s))
                .map(str::to_owned)
        })
        .unwrap_or_else(|| crate::config::system_lang().to_owned());
    Ok(args)
}

/// Reject malformed arguments before parsing them or opening the profile.
/// Lossy conversion could silently target a different file.
pub fn run_process() -> i32 {
    let args = std::env::args_os()
        .skip(1)
        .map(|s| s.into_string())
        .collect::<Result<Vec<_>, _>>();
    match args {
        Ok(words) => main(words),
        Err(_) => {
            let as_json = std::env::args_os().skip(1).any(|s| s == "--json");
            let mut ctx = Context::new(PathBuf::new());
            ctx.lang = std::env::var("CHIMERA_LANG")
                .ok()
                .filter(|s| valid_lang(s))
                .unwrap_or_else(|| crate::config::system_lang().to_owned());
            let message = if ctx.lang == "en" {
                "Command arguments must be valid Unicode."
            } else {
                "Аргументы команды должны быть в корректной кодировке Unicode."
            };
            fail(&ctx, as_json, "", 2, anyhow::anyhow!(message))
        }
    }
}

pub fn main(raw: Vec<String>) -> i32 {
    let as_json = raw.iter().any(|s| s == "--json");
    let root = std::env::var_os("CHIMERA_ROOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok()?.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let root = if std::env::var_os("CHIMERA_ROOT").is_none()
        && !raw
            .iter()
            .any(|a| a == "--root" || a.starts_with("--root="))
    {
        match crate::update::bundle::application_root(&root) {
            Ok(path) => path,
            Err(e) => return fail(&Context::new(root), as_json, "", 1, e),
        }
    } else {
        root
    };
    let mut ctx = Context::new(root);
    let mut args = match parse_globals(&mut ctx, raw) {
        Ok(args) => args,
        Err(e) => return fail(&ctx, as_json, "", 2, e),
    };
    if args.is_empty() && !as_json && usage::default_window() {
        args.push("--window".into());
    }
    if args.is_empty()
        || args.first().is_some_and(|s| s == "help")
        || args.iter().any(|s| s == "-h" || s == "--help")
    {
        args.retain(|s| !matches!(s.as_str(), "help" | "-h" | "--help"));
        usage::help(&ctx, &args, as_json);
        return 0;
    }
    if args == ["--version"] {
        args[0] = "version".into();
    }
    if args == ["--window", "--tray"] || args == ["--tray", "--window"] {
        args = vec!["--tray".into()];
    }
    if args.len() == 1 && matches!(args[0].as_str(), "--window" | "--tray" | "--headless") {
        if as_json {
            return usage::interactive_json(&ctx, &args[0]);
        }
        if args[0] != "--headless" && !usage::graphical_session() {
            let error = if ctx.lang == "en" {
                anyhow::anyhow!(
                    "No graphical display. Run chimera tui for the terminal menu or chimera start for background mode."
                )
            } else {
                anyhow::anyhow!(
                    "Нет графической сессии. Для меню в терминале используйте chimera tui, для фонового запуска — chimera start."
                )
            };
            return fail(&ctx, false, "start", 2, error);
        }
        return match host::launch(&ctx, &args[0]) {
            Ok(()) => 0,
            Err(e) => fail(&ctx, as_json, "start", 1, e),
        };
    }
    let (act, argv) = match resolve(&args) {
        Ok(resolved) => resolved,
        Err(e) => return fail(&ctx, as_json, "", 2, usage::parse_error(&ctx, &args, e)),
    };
    if as_json && act.group == "tui" {
        return usage::interactive_json(&ctx, "tui");
    }
    if as_json && argv == ["service", "run"] {
        return usage::interactive_json(&ctx, "service run");
    }
    let cmd = act.command();
    if let Err(e) = diagnostics::validate(&ctx, &argv) {
        return fail(&ctx, as_json, &cmd, 2, e);
    }
    match execute(&ctx, &argv) {
        Ok(data) => {
            let ok = succeeded(act, &data);
            if as_json {
                emit(
                    &json!({"schema":1,"ok":ok,"command":cmd,"level":act.level,"data":data})
                        .to_string(),
                    false,
                );
            } else {
                emit(&human(&ctx, act, &argv, &data), false);
            }
            i32::from(!ok)
        }
        Err(e) => fail(
            &ctx,
            as_json,
            &cmd,
            if e.is::<NotRunning>() { 3 } else { 1 },
            e,
        ),
    }
}
