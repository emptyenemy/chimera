//! Translate CLI or legacy API calls to validated application commands. A
//! client transfers bytes, never permission to open a path on the server.
use super::*;
use serde_json::json;

#[derive(Debug)]
pub(super) struct Forbidden;
impl std::fmt::Display for Forbidden {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Forbidden command")
    }
}
impl std::error::Error for Forbidden {}

fn read_input(path: &str) -> Result<Vec<u8>> {
    let source: Box<dyn Read> = if path == "-" {
        Box::new(io::stdin())
    } else {
        Box::new(File::open(path)?)
    };
    let mut bytes = Vec::new();
    source.take((MAX_FILE + 1) as u64).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_FILE, "Input exceeds 2 MiB");
    Ok(bytes)
}

fn file_flag(args: &[String]) -> Result<Option<usize>> {
    let mut positions = args
        .iter()
        .enumerate()
        .filter(|(_, s)| s.as_str() == "--file");
    let index = positions.next().map(|(i, _)| i + 1);
    ensure!(positions.next().is_none(), "Duplicate --file");
    Ok(index)
}

/// Called on both ends after canonicalization (positional args, then flags).
fn input_index(action: &crate::Action, args: &[String]) -> Result<Option<usize>> {
    match (action.group.as_str(), action.name.as_str()) {
        ("lists", "save") => file_flag(args),
        ("config", "import" | "import-preview")
        | ("winws", "strategy-check" | "strategy-import") => Ok(Some(2)),
        ("winws", "strategy-save") => Ok(Some(3)),
        _ => {
            ensure!(
                !action.args.iter().any(|a| a.slug == "file") || action.key() == "config.export",
                Forbidden
            );
            Ok(None)
        }
    }
}

pub(super) struct Upload {
    pub(super) body: Value,
    target: Option<String>,
}

impl Upload {
    pub(super) fn prepare(ctx: &Context, args: &[String]) -> Result<Self> {
        let (mut target, mut input) = (None, None);
        let mut args = args.to_vec();
        if !args.first().is_some_and(|s| s.starts_with('@')) {
            let (action, canonical) = crate::resolve(&args)?;
            args = canonical;
            let key = action.key();
            match key.as_str() {
                "config.export" => {
                    if let Some(i) = file_flag(&args)? {
                        target = Some(args.remove(i));
                        args.remove(i - 1);
                    }
                }
                "proxy.link" if args.get(2).is_some_and(|a| a == "-") => {
                    let text = String::from_utf8(read_input("-")?)?;
                    ensure!(
                        !text.trim().is_empty() && !text.trim().starts_with('-'),
                        "Invalid proxy link"
                    );
                    args[2] = text.trim().into();
                }
                _ => (),
            }
            let source = input_index(action, &args)?;
            if key == "lists.save" {
                let text = crate::lists::read_save_input(ctx, source.map(|i| args[i].as_str()))?;
                input = Some(URL_SAFE_NO_PAD.encode(text));
                if let Some(i) = source {
                    args[i] = "-".into();
                } else {
                    args.extend(["--file".into(), "-".into()]);
                }
            } else if let Some(i) = source {
                input = Some(URL_SAFE_NO_PAD.encode(read_input(&args[i])?));
                args[i] = "-".into();
            }
        }
        let body = json!({"args":args,"lang":ctx.lang,"reveal":ctx.show_secrets,"input":input});
        Ok(Self { body, target })
    }

    pub(super) fn finish(self, value: Value) -> Result<Value> {
        if let Some(target) = self.target {
            let text = value["config"].as_str().context("Missing configuration")?;
            crate::atomic_write(Path::new(&target), text.as_bytes())?;
            Ok(json!({"file":target}))
        } else {
            Ok(value)
        }
    }
}

pub(super) fn invoke(ctx: &Context, args: &[String], input: Option<Vec<u8>>) -> Result<Value> {
    let (action, mut args) = crate::resolve(args)?;
    ensure!(!crate::cli::local_only(&args), Forbidden);
    let mut temporary = None;
    match action.key().as_str() {
        "config.export" => ensure!(file_flag(&args)?.is_none(), Forbidden),
        "proxy.link" => ensure!(!args.iter().any(|a| a == "-"), Forbidden),
        "lists.save" => ensure!(file_flag(&args)?.is_some(), Forbidden),
        _ => (),
    }
    if let Some(index) = input_index(action, &args)? {
        let bytes = input.ok_or(Forbidden)?;
        ensure!(args[index] == "-" && bytes.len() <= MAX_FILE, Forbidden);
        let mut file = private_file(&ctx.data)?;
        file.write_all(&bytes)?;
        file.flush()?;
        args[index] = file
            .path()
            .to_str()
            .context("Invalid upload path")?
            .to_owned();
        temporary = Some(file);
    } else {
        ensure!(input.is_none(), Forbidden);
    }
    let result = ctx.run(&args);
    drop(temporary);
    result
}

fn native(ctx: &Context, mut data: Value) -> Result<Value> {
    let args: Vec<String> = serde_json::from_value(data["args"].take())?;
    if let [control] = args.as_slice()
        && matches!(control.as_str(), "@hello" | "@stop" | "@restart" | "@show")
    {
        return crate::host::request(control);
    }
    let input = data["input"]
        .as_str()
        .map(|s| URL_SAFE_NO_PAD.decode(s))
        .transpose()?;
    invoke(ctx, &args, input)
}

pub(super) fn redact(ctx: &Context, value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, item) in map {
                if matches!(key.as_str(), "link" | "subscription")
                    && let Some(s) = item.as_str()
                    && !s.is_empty()
                    && !s.starts_with("tg://")
                {
                    let scheme = s.split_once("://").map(|(scheme, _)| scheme).filter(|s| {
                        s.len() <= 20
                            && s.bytes()
                                .all(|c| c.is_ascii_alphanumeric() || b"+.-".contains(&c))
                    });
                    let prefix = scheme.map(|s| format!("{s}://")).unwrap_or_default();
                    *item = Value::String(prefix + &ctx.tr("msg.modules.control.hidden"));
                } else {
                    redact(ctx, item)
                }
            }
        }
        Value::Array(rows) => {
            for item in rows {
                redact(ctx, item)
            }
        }
        _ => (),
    }
}

pub(super) fn dispatch(ctx: &Context, path: &str, data: Value) -> Result<Value> {
    let mut ctx = ctx.clone();
    ctx.show_secrets = data["reveal"] == true;
    if let Some(lang @ ("ru" | "en")) = data["lang"].as_str() {
        ctx.lang = lang.into();
    }
    let mut result = match path {
        "/command" => native(&ctx, data)?,
        "/api" => legacy::dispatch(&ctx, data)?,
        "/control" => {
            let action = data["action"].as_str().ok_or(Forbidden)?;
            crate::host::request(match action {
                "quit" => "@stop",
                "restart" => "@restart",
                _ => bail!(Forbidden),
            })?;
            json!({"action":action})
        }
        _ => bail!(Forbidden),
    };
    if !ctx.show_secrets {
        redact(&ctx, &mut result);
    }
    Ok(result)
}
