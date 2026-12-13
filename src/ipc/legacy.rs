//! Protocol 1 JSON method compatibility. Keep this adapter separate from the
//! native command endpoint, which never accepts method names.
use super::commands::{Forbidden, invoke};
use super::*;
use serde_json::json;
fn strings(value: &Value) -> Result<Vec<&str>> {
    value
        .as_array()
        .ok_or(Forbidden)?
        .iter()
        .map(|v| v.as_str().ok_or_else(|| Forbidden.into()))
        .collect()
}

pub(super) fn tuning_args(args: &[Value]) -> Result<Vec<String>> {
    ensure!(args.len() <= 3, Forbidden);
    let mut cmd = vec!["fix".into(), "run".into()];
    if let Some(selected) = args.first().filter(|v| !v.is_null()) {
        let services = strings(selected)?;
        ensure!(
            services
                .iter()
                .all(|name| !name.is_empty() && !name.starts_with('-')),
            Forbidden
        );
        cmd.extend(services.into_iter().map(str::to_string));
    }
    match args.get(1) {
        None => (),
        Some(mode) if mode == "test-strategies" => cmd.push("--test-strategies".into()),
        Some(mode) if mode == "smart" => cmd.push("--smart".into()),
        Some(mode) if mode == "fast" => (),
        _ => bail!(Forbidden),
    }
    if let Some(selected) = args.get(2).filter(|v| !v.is_null()) {
        let steps = strings(selected)?;
        ensure!(
            !steps.is_empty()
                && steps
                    .iter()
                    .all(|step| matches!(*step, "strategy" | "hosts" | "dns" | "proxy")),
            Forbidden
        );
        cmd.extend(["--only".into(), steps.join(",")]);
    }
    Ok(crate::resolve(&cmd)?.1)
}

// Legacy clients poll logs with byte offsets. Never send the tail of a
// credential that straddles the supplied offset or the bounded read window.
fn log_chunk(ctx: &Context, method: &str, offset: u64) -> Result<Value> {
    use std::io::{Seek, SeekFrom};
    use std::sync::LazyLock;
    const LIMIT: u64 = 256 * 1024;
    static ANSI: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap());
    let filename = match method {
        "proxy_log" => "proxy.log",
        "tg_log" => "tgproxy.log",
        "winws_log" => "winws.log",
        _ => bail!(Forbidden),
    };
    let dir = ctx.data.join("logs");
    let path = dir.join(filename);
    ensure!(!dir.is_symlink() && !path.is_symlink(), Forbidden);
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(json!({"offset":0,"data":"","reset":offset!=0}));
        }
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    ensure!(meta.is_file(), Forbidden);
    let size = meta.len();
    let reset = offset == 0 || offset > size || size - offset > LIMIT;
    let start = if reset {
        size.saturating_sub(LIMIT)
    } else {
        offset
    };
    let from = start.saturating_sub(1);
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(size - from).read_to_end(&mut bytes)?;
    let skip = if start > 0 {
        bytes
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |i| i + 1)
    } else {
        0
    };
    let text = String::from_utf8_lossy(&bytes[skip..]);
    let data = crate::diagnostics::mask(&ANSI.replace_all(&text, ""));
    Ok(json!({"offset":from+bytes.len() as u64,"data":data,"reset":reset}))
}

// Only single-method commands with an unambiguous schema are translated
// generically. Composite actions need explicit conversions, never reflection.
pub(super) fn dispatch(ctx: &Context, data: Value) -> Result<Value> {
    let method = data["method"].as_str().ok_or(Forbidden)?;
    let mut args = match &data["args"] {
        Value::String(s) => serde_json::from_str::<Vec<Value>>(s)?,
        Value::Array(values) => values.clone(),
        Value::Null => vec![],
        _ => bail!(Forbidden),
    };
    let mut local = ctx.clone();
    if matches!(
        method,
        "config_backup_create"
            | "config_verify"
            | "config_verified"
            | "config_backups"
            | "config_backup_compare"
            | "config_backup_preview"
            | "config_backup_restore"
    ) && let Some(lang @ ("ru" | "en")) = args.last().and_then(Value::as_str)
    {
        local.lang = lang.into();
        args.pop();
    }
    let ctx = &local;
    let arg = |i: usize| args.get(i).and_then(Value::as_str).ok_or(Forbidden);
    match method {
        "winws_log" | "tg_log" | "proxy_log" if args.len() <= 1 => {
            let offset = match args.first() {
                None => 0,
                Some(n) => n.as_u64().ok_or(Forbidden)?,
            };
            return log_chunk(ctx, method, offset);
        }
        "autotune_start" => {
            let cmd = tuning_args(&args)?;
            if crate::host::remote_desktop() {
                return super::request(ctx, &cmd)?
                    .ok_or_else(|| anyhow::anyhow!("cli.err.not_running"));
            }
            crate::trial::guard(ctx, &cmd)?;
            return crate::fix::start_background(ctx, &cmd);
        }
        "config_export" if args.len() <= 2 => {
            let sections = args
                .first()
                .filter(|v| !v.is_null())
                .map(strings)
                .transpose()?
                .unwrap_or_default();
            let lists = args
                .get(1)
                .filter(|v| !v.is_null())
                .map(strings)
                .transpose()?;
            return Ok(crate::config::export_text(ctx, &sections, lists.as_deref())?.into());
        }
        "config_import_preview" if args.len() == 1 => {
            return invoke(
                ctx,
                &["config".into(), "import-preview".into(), "-".into()],
                Some(arg(0)?.as_bytes().to_vec()),
            );
        }
        "config_import_apply" if (2..=3).contains(&args.len()) => {
            let sections = strings(&args[1])?;
            if sections.is_empty() {
                return Ok(json!({"applied":{},"skipped":{},"errors":[],"backup":null}));
            }
            ensure!(
                sections
                    .iter()
                    .all(|s| !s.contains(',') && !s.starts_with('-')),
                Forbidden
            );
            let mut cmd = vec![
                "config".into(),
                "import".into(),
                "-".into(),
                "--sections".into(),
                sections.join(","),
            ];
            if args.get(2) == Some(&Value::Bool(true)) {
                cmd.push("--confirm".into());
            }
            return invoke(ctx, &cmd, Some(arg(0)?.as_bytes().to_vec()));
        }
        "winws_strategy_import" if args.len() == 1 => {
            return invoke(
                ctx,
                &["winws".into(), "strategy-import".into(), "-".into()],
                Some(arg(0)?.as_bytes().to_vec()),
            );
        }
        "winws_strategy_check" if (2..=3).contains(&args.len()) => {
            let mut cmd = vec![
                "winws".into(),
                "strategy-check".into(),
                "-".into(),
                "--format".into(),
                arg(1)?.into(),
            ];
            if let Some(engine) = args.get(2).and_then(Value::as_str) {
                cmd.extend(["--engine".into(), engine.into()]);
            }
            return invoke(ctx, &cmd, Some(arg(0)?.as_bytes().to_vec()));
        }
        "winws_strategy_save" if args.len() == 5 => {
            let mut cmd = vec![
                "winws".into(),
                "strategy-save".into(),
                arg(1)?.into(),
                "-".into(),
                "--format".into(),
                arg(3)?.into(),
                "--desc".into(),
                arg(2)?.into(),
            ];
            if let Some(id) = args[0].as_str() {
                cmd.extend(["--id".into(), id.into()]);
            }
            return invoke(ctx, &cmd, Some(arg(4)?.as_bytes().to_vec()));
        }
        "doctor_run" if args.is_empty() => return invoke(ctx, &["doctor".into()], None),
        "doctor_report" if args.len() <= 1 => {
            return Ok(invoke(ctx, &["doctor".into(), "--report".into()], None)?["report"].take());
        }
        "dns_ping" if args.is_empty() => return invoke(ctx, &["dns".into(), "ping".into()], None),
        "dns_ping_one" if args.len() == 1 => {
            return invoke(ctx, &["dns".into(), "ping".into(), arg(0)?.into()], None);
        }
        "dns_probe_config" if args.is_empty() => {
            return invoke(ctx, &["dns".into(), "probe-config".into()], None);
        }
        "dns_set_probe_config" if args.len() == 2 => {
            return invoke(
                ctx,
                &[
                    "dns".into(),
                    "probe-config".into(),
                    "--bypass".into(),
                    arg(0)?.into(),
                    "--ad".into(),
                    arg(1)?.into(),
                ],
                None,
            );
        }
        "upstream_check_updates" if args.is_empty() => {
            return invoke(ctx, &["sources".into(), "check".into()], None);
        }
        "upstream_check_one" if args.len() == 1 => {
            return invoke(
                ctx,
                &["sources".into(), "check".into(), arg(0)?.into()],
                None,
            );
        }
        "block_check_one" | "chebur_check_one" if args.len() == 1 => {
            let key = if method == "block_check_one" {
                "local"
            } else {
                "registry"
            };
            return Ok(invoke(
                ctx,
                &[
                    "check".into(),
                    "site".into(),
                    arg(0)?.into(),
                    "--only".into(),
                    key.into(),
                ],
                None,
            )?[key]
                .take());
        }
        "hosts_set_assignments" if args.len() == 1 => {
            let mut cmd = vec!["hosts".into(), "assign".into(), "--replace".into()];
            for (key, item) in args[0].as_object().ok_or(Forbidden)? {
                ensure!(!key.starts_with('-') && !key.contains('='), Forbidden);
                cmd.push(format!("{key}={}", strings(item)?.join(",")));
            }
            return invoke(ctx, &cmd, None);
        }
        "tg_set_advanced" | "hosts_set_background" if args.len() == 1 => {
            let mut cmd: Vec<String> = if method == "tg_set_advanced" {
                vec!["tg".into(), "advanced".into()]
            } else {
                vec!["hosts".into(), "background".into()]
            };
            for (key, item) in args[0].as_object().ok_or(Forbidden)? {
                ensure!(!key.starts_with('-') && !key.contains('='), Forbidden);
                cmd.push(format!(
                    "{key}={}",
                    item.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| item.to_string())
                ));
            }
            return invoke(ctx, &cmd, None);
        }
        "app_info" if args.is_empty() => {
            return Ok(invoke(ctx, &["status".into()], None)?["app"].take());
        }
        "lists_all" if args.is_empty() => {
            return invoke(ctx, &["lists".into(), "show".into()], None);
        }
        "lists_read" if args.len() == 1 => {
            return Ok(
                invoke(ctx, &["lists".into(), "show".into(), arg(0)?.into()], None)?["content"]
                    .take(),
            );
        }
        "lists_save" if args.len() == 2 => {
            return invoke(
                ctx,
                &[
                    "lists".into(),
                    "save".into(),
                    arg(0)?.into(),
                    "--file".into(),
                    "-".into(),
                ],
                Some(arg(1)?.as_bytes().to_vec()),
            );
        }
        "config_set"
            if !matches!(
                arg(0)?,
                "ui_backend"
                    | "auto_elevate"
                    | "close_to_tray"
                    | "update_channel"
                    | "update_check"
                    | "theme"
                    | "lang"
                    | "appearance"
                    | "appearance_custom"
                    | "autotune_watch"
                    | "autotune_steps"
                    | "autotune_exclude"
            ) =>
        {
            bail!(Forbidden)
        }
        "winws_start" if args.len() <= 1 => {
            let mut cmd = vec!["winws".into(), "start".into()];
            if !args.is_empty() && !args[0].is_null() {
                cmd.push(arg(0)?.into());
            }
            return invoke(ctx, &cmd, None);
        }
        "proxy_set_link" if args.len() == 1 && arg(0)?.is_empty() => {
            return invoke(
                ctx,
                &["proxy".into(), "link".into(), "--clear".into()],
                None,
            );
        }
        _ => (),
    }
    invoke(ctx, &arguments(method, &args)?, None)
}

/// Map simple, registry-backed calls to positional arguments and options.
/// Callers still pass the result through the same validator as native IPC.
pub(super) fn arguments(method: &str, args: &[Value]) -> Result<Vec<String>> {
    let action = crate::catalog()
        .iter()
        .find(|action| {
            (action.methods.len() == 1 && action.methods[0] == method
                || method == "tg_set_config" && action.key() == "tg.config")
                && args.starts_with(&action.fixed)
        })
        .ok_or(Forbidden)?;
    let mut cmd = vec![action.group.clone()];
    if !action.name.is_empty() {
        cmd.push(action.name.clone())
    }
    let values = &args[action.fixed.len()..];
    ensure!(values.len() <= action.args.len(), Forbidden);
    for (spec, value) in action.args.iter().zip(values) {
        if value.is_null() && (spec.optional || spec.flag) {
            continue;
        }
        if spec.kind == "switch" {
            if value.as_bool().ok_or(Forbidden)? {
                cmd.push(format!("--{}", spec.name));
            }
            continue;
        }
        if spec.flag {
            cmd.push(format!("--{}", spec.name));
        }
        let mut push = |s: &str| -> Result<()> {
            ensure!(!s.starts_with("--"), Forbidden);
            cmd.push(s.into());
            Ok(())
        };
        match spec.kind.as_str() {
            "str" if method == "trial_start" && spec.slug == "domains" && value.is_array() => {
                let domains = value.as_array().ok_or(Forbidden)?;
                ensure!((1..=6).contains(&domains.len()), Forbidden);
                push(&strings(value)?.join(","))?;
            }
            "names" | "names1" => {
                for item in value.as_array().ok_or(Forbidden)? {
                    push(item.as_str().ok_or(Forbidden)?)?;
                }
            }
            "bool" | "int" | "value" => push(&value.to_string())?,
            _ => push(value.as_str().ok_or(Forbidden)?)?,
        }
    }
    Ok(cmd)
}
