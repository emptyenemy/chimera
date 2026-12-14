//! Built-in and user-defined strategies. A strategy is a text file, never a shell script.
pub(crate) mod port;

use crate::{Context, atomic_write};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

fn validate_engine(ctx: &Context, engine: &str) -> Result<()> {
    ensure!(
        matches!(engine, "zapret1" | "zapret2"),
        "{}",
        ctx.tr("err.winws.engine_unknown").replace("{p0}", engine)
    );
    Ok(())
}

fn directory(ctx: &Context, engine: &str, custom: bool) -> PathBuf {
    if custom {
        ctx.data.join("strategies")
    } else if cfg!(target_os = "macos") && engine == "zapret1" {
        ctx.root.join("assets/zapret-mac")
    } else if engine == "zapret1" {
        ctx.root.join("strategies/winws1")
    } else {
        ctx.root.join("strategies")
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

fn path(ctx: &Context, engine: &str, id: &str, writing: bool) -> Result<PathBuf> {
    ensure!(
        valid_id(id),
        "{}",
        ctx.tr("err.winws.manager.invalid_strategy_id")
    );
    let custom = id.starts_with("my-");
    ensure!(
        !writing || custom,
        "{}",
        ctx.tr("err.winws.strategy_builtin")
    );
    let folder = directory(ctx, engine, custom);
    let path = folder.join(format!("{id}.txt"));
    ensure!(
        !folder.is_symlink() && !path.is_symlink(),
        "{}",
        ctx.tr("err.winws.manager.invalid_strategy_id")
    );
    Ok(path)
}

fn header(line: &str) -> Option<(&'static str, &str)> {
    let (key, value) = line.trim().strip_prefix('#')?.split_once(':')?;
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    ["name", "desc", "format", "order", "source"]
        .into_iter()
        .find(|k| k.eq_ignore_ascii_case(key.trim()))
        .map(|k| (k, value))
}

fn metadata(id: &str, text: &str, engine: &str) -> Value {
    let custom = id.starts_with("my-");
    let mut meta = json!({"id":id,"name":id,"desc":"","order":"999","source":"","custom":custom});
    for line in text.lines().map(str::trim) {
        if let Some((key, value)) = header(line) {
            meta[key] = json!(value);
        } else if !line.is_empty() && !line.starts_with('#') {
            break;
        }
    }
    let fmt = if custom {
        meta["order"] = json!("10000");
        if meta["format"] == "zapret1" {
            "zapret1"
        } else {
            "zapret2"
        }
    } else {
        engine
    };
    meta["format"] = json!(fmt);
    meta["runnable"] = json!(engine == "zapret2" || fmt == "zapret1");
    meta
}

// An early bundle installed the retired example in persistent profiles.
// Only skip the pristine file. Edited files and personal strategies survive.
fn retired(id: &str, engine: &str, text: &str) -> bool {
    use sha2::{Digest, Sha256};
    engine == "zapret2"
        && id.eq_ignore_ascii_case("default")
        && crate::hex(&Sha256::digest(text.replace("\r\n", "\n").as_bytes()))
            == "928258e307f8946d5479c49ad9ffe9f065e22bf902b14d0ec30c000b89938624"
}

pub(super) fn strategies(ctx: &Context, engine: &str) -> Result<Vec<Value>> {
    validate_engine(ctx, engine)?;
    let mut entries = Vec::new();
    for custom in [false, true] {
        let dir = directory(ctx, engine, custom);
        if !dir.try_exists()? || dir.is_symlink() {
            continue;
        }
        for item in fs::read_dir(dir)? {
            let item = item?;
            if !item.file_type()?.is_file() {
                continue;
            }
            let name = item.file_name();
            let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".txt")) else {
                continue;
            };
            if id == "LICENSE" || !valid_id(id) || id.starts_with("my-") != custom {
                continue;
            }
            let text = fs::read_to_string(item.path())?;
            if retired(id, engine, &text) {
                continue;
            }
            entries.push(metadata(id, text.trim_start_matches('\u{feff}'), engine));
        }
    }
    entries.sort_by_cached_key(|m| {
        let order = m["order"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(999);
        let id = m["id"].as_str().unwrap_or_default();
        let name = if m["custom"] == true {
            m["name"].as_str().unwrap_or_default().to_lowercase()
        } else {
            id.into()
        };
        (order, name, id.to_owned())
    });
    Ok(entries)
}

fn get(ctx: &Context, engine: &str, id: &str) -> Result<Value> {
    let file = path(ctx, engine, id, false)?;
    ensure!(
        file.is_file(),
        "{}",
        ctx.tr("err.winws.manager.strategy_was_not_found")
            .replace("{p0}", id)
    );
    let raw = fs::read_to_string(file)?;
    ensure!(
        !retired(id, engine, &raw),
        "{}",
        ctx.tr("err.winws.manager.strategy_was_not_found")
            .replace("{p0}", id)
    );
    let text = raw.trim_start_matches('\u{feff}');
    let meta = metadata(id, text, engine);
    let body = text
        .lines()
        .filter(|s| header(s).is_none())
        .skip_while(|s| s.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Ok(
        json!({"id":id,"name":meta["name"],"desc":meta["desc"],"format":meta["format"],
        "custom":meta["custom"],"text":format!("{}\n",body.trim_end())}),
    )
}

fn clean<'a>(ctx: &Context, text: &'a str) -> Result<Vec<&'a str>> {
    let mut args = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let arg = line.trim();
        if arg.is_empty() || arg.starts_with('#') {
            continue;
        }
        ensure!(
            arg.starts_with("--") && !arg.contains(['\0', '\r']),
            "{}",
            ctx.tr("err.winws.strategy_bad_line")
                .replace("{p0}", &format!("№ {}", index + 1))
        );
        args.push(arg);
    }
    ensure!(!args.is_empty(), "{}", ctx.tr("err.winws.strategy_empty"));
    Ok(args)
}

fn engine_lines(ctx: &Context, text: &str, fmt: &str, engine: &str) -> Result<Vec<String>> {
    validate_engine(ctx, fmt)?;
    validate_engine(ctx, engine)?;
    let args = clean(ctx, text)?;
    if engine != fmt {
        ensure!(
            engine == "zapret2",
            "{}",
            ctx.tr("err.winws.zapret2_strategy_on_zapret1")
        );
        return port::translate(&args).map_err(|e| {
            anyhow::anyhow!(
                "{}",
                ctx.tr("err.winws.port_failed")
                    .replace("{p0}", &e.to_string())
            )
        });
    }
    // A strategy may select network filters, never process ownership, output
    // files or arbitrary Lua code. Long-option abbreviations are unsafe here.
    for &arg in &args {
        let key = arg.split_once('=').map_or(arg, |(key, _)| key);
        let allowed = match key {
            "--lua-init" => {
                port::LUA_INIT.contains(&arg)
                    || matches!(
                        arg,
                        "--lua-init=@{FLOWSEAL}/quic-upgrade.lua"
                            | "--lua-init=@{FLOWSEAL}/wssize-compensate.lua"
                            | "--lua-init=@{FLOWSEAL}/wssize-retry.lua"
                    )
            }
            "--name" | "--template" | "--import" | "--ipcache-hostname" | "--ipcache-lifetime" => {
                engine == "zapret2"
            }
            "--debug" => matches!(arg, "--debug=0" | "--debug=1" | "--debug=2"),
            "--new"
            | "--skip"
            | "--filter-tcp"
            | "--filter-udp"
            | "--filter-l3"
            | "--filter-l7"
            | "--filter-ssid"
            | "--filter-nlm"
            | "--filter-icmp"
            | "--filter-ipp"
            | "--hostlist"
            | "--hostlist-domains"
            | "--hostlist-exclude"
            | "--hostlist-exclude-domains"
            | "--ipset"
            | "--ipset-ip"
            | "--ipset-exclude"
            | "--ipset-exclude-ip"
            | "--ip-id"
            | "--blob"
            | "--payload"
            | "--lua-desync"
            | "--in-range"
            | "--out-range"
            | "--wssize"
            | "--wsize"
            | "--wssize-cutoff"
            | "--hostcase"
            | "--hostspell"
            | "--hostnospace"
            | "--domcase"
            | "--methodeol"
            | "--dpi-desync" => true,
            _ => {
                key.starts_with("--wf-")
                    || (key.starts_with("--dpi-desync-") && key != "--dpi-desync-fwmark")
            }
        };
        ensure!(
            allowed,
            "{}",
            if ctx.lang == "ru" {
                format!("Недопустимый параметр управляемой стратегии: {key}")
            } else {
                format!("Unsupported managed strategy option: {key}")
            }
        );
    }
    Ok(args.into_iter().map(str::to_owned).collect())
}

pub(super) fn lines(ctx: &Context, id: &str, engine: &str) -> Result<Vec<String>> {
    let strategy = get(ctx, engine, id)?;
    engine_lines(
        ctx,
        strategy["text"].as_str().unwrap_or_default(),
        strategy["format"].as_str().unwrap_or_default(),
        engine,
    )
}

fn save(
    ctx: &Context,
    id: Option<&str>,
    name: &str,
    desc: &str,
    fmt: &str,
    text: &str,
) -> Result<Value> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let desc = desc.split_whitespace().collect::<Vec<_>>().join(" ");
    ensure!(
        !name.is_empty(),
        "{}",
        ctx.tr("err.winws.strategy_name_empty")
    );
    validate_engine(ctx, fmt)?;
    clean(ctx, text)?;
    let warning = if fmt == "zapret1" {
        engine_lines(ctx, text, fmt, "zapret2")
            .err()
            .map(|e| e.to_string())
    } else {
        None
    };
    let mut content = format!("# name: {name}\n");
    if !desc.is_empty() {
        content.push_str(&format!("# desc: {desc}\n"));
    }
    content.push_str(&format!("# format: {fmt}\n\n"));
    let body = text
        .lines()
        .filter(|s| header(s).is_none())
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    content.push_str(body.trim_end());
    content.push('\n');
    let saved_id = if let Some(id) = id.filter(|s| !s.is_empty()) {
        atomic_write(&path(ctx, fmt, id, true)?, content.as_bytes())?;
        id.to_owned()
    } else {
        let mut slug = name
            .to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        slug.truncate(32);
        if slug.is_empty() {
            slug = "strategy".into();
        }
        let folder = directory(ctx, fmt, true);
        ensure!(
            !folder.is_symlink(),
            "{}",
            ctx.tr("err.winws.manager.invalid_strategy_id")
        );
        fs::create_dir_all(&folder)?;
        // Do not overwrite another simultaneous create of the same slug.
        use std::io::Write;
        let mut temp = tempfile::NamedTempFile::new_in(&folder)?;
        temp.write_all(content.as_bytes())?;
        temp.as_file().sync_all()?;
        let mut n = 1;
        loop {
            let id = if n == 1 {
                format!("my-{slug}")
            } else {
                format!("my-{slug}-{n}")
            };
            match temp.persist_noclobber(path(ctx, fmt, &id, true)?) {
                Ok(_) => break id,
                Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => {
                    temp = err.file;
                    n += 1;
                }
                Err(err) => return Err(err.error.into()),
            }
        }
    };
    let mut data = get(ctx, fmt, &saved_id)?;
    data["warning"] = json!(warning);
    Ok(data)
}

pub(super) fn run(ctx: &Context, args: &[String], engine: &str) -> Result<Value> {
    validate_engine(ctx, engine)?;
    let action = args.get(1).context("Missing strategy action")?.as_str();
    let mut positional = Vec::new();
    let mut flags = std::collections::HashMap::new();
    let mut iter = args.iter().skip(2).map(String::as_str);
    while let Some(arg) = iter.next() {
        if let Some(key) = arg.strip_prefix("--") {
            let (key, inline) = key
                .split_once('=')
                .map_or((key, None), |(k, v)| (k, Some(v)));
            ensure!(
                matches!(
                    (action, key),
                    ("strategy-save", "format" | "id" | "desc")
                        | ("strategy-check", "engine" | "format")
                ),
                "Unknown option --{key}"
            );
            let value = inline
                .or_else(|| iter.next())
                .with_context(|| format!("Missing --{key} value"))?;
            flags.insert(key, value);
        } else {
            positional.push(arg);
        }
    }
    ensure!(
        positional.len() == if action == "strategy-save" { 2 } else { 1 },
        "chimera winws {action} --help"
    );
    let first = positional[0];
    match action {
        "strategy-show" => get(ctx, engine, first),
        "strategy-delete" => {
            let file = path(ctx, engine, first, true)?;
            ensure!(
                file.is_file(),
                "{}",
                ctx.tr("err.winws.manager.strategy_was_not_found")
                    .replace("{p0}", first)
            );
            fs::remove_file(file)?;
            Ok(Value::Null)
        }
        "strategy-save" | "strategy-check" | "strategy-import" => {
            let file = positional[usize::from(action == "strategy-save")];
            let file_error = |message: &str| {
                ctx.tr("cli.err.file_read")
                    .replace("{error}", message)
                    .replace("{path}", file)
            };
            ensure!(
                std::path::Path::new(file).is_file(),
                "{}",
                file_error(if ctx.lang == "ru" {
                    "нужен обычный файл"
                } else {
                    "expected a regular file"
                })
            );
            let raw = fs::read_to_string(file)
                .map_err(|e| anyhow::anyhow!("{}", file_error(&e.to_string())))?;
            let text = raw.trim_start_matches('\u{feff}');
            if action == "strategy-import" {
                let imported = port::parse_bat(text)?;
                let format = if port::native(&imported) {
                    "zapret2"
                } else {
                    "zapret1"
                };
                return Ok(json!({"format":format,"text":format!("{}\n",imported.join("\n"))}));
            }
            let fmt = flags.get("format").copied().unwrap_or(
                if text.lines().map(str::trim).any(|s| {
                    s.starts_with("--lua-desync")
                        || s.starts_with("--lua-init")
                        || s.starts_with("--wf-tcp-out=")
                        || s.starts_with("--wf-udp-out=")
                }) {
                    "zapret2"
                } else {
                    "zapret1"
                },
            );
            if action == "strategy-save" {
                save(
                    ctx,
                    flags.get("id").copied(),
                    first,
                    flags.get("desc").copied().unwrap_or_default(),
                    fmt,
                    text,
                )
            } else {
                let target = flags.get("engine").copied().unwrap_or(engine);
                super::dry_run(
                    ctx,
                    engine_lines(ctx, text, fmt, target)?,
                    target,
                    fmt != target,
                )
            }
        }
        _ => bail!("Unknown strategy action"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(target_os = "macos"))]
    use std::path::Path;
    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|s| s.to_string()).collect()
    }
    const SAMPLE: &str = "--wf-tcp=443\n--filter-tcp=443\n--dpi-desync=fake\n";

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn exact_conversion_of_every_shipped_strategy() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let ctx = Context::new(root.into());
        let dir = root.join("strategies");
        let upstream = root.join("upstream/zapret-discord-youtube");
        let mut count = 0;
        for entry in fs::read_dir(dir.join("winws1"))? {
            let item = entry?;
            if item.path().extension().is_none_or(|s| s != "txt") {
                continue;
            }
            let legacy = fs::read_to_string(item.path())?;
            let args = engine_lines(&ctx, &legacy, "zapret1", "zapret2")?;
            assert!(args.iter().any(|a| a.starts_with("--lua-desync=")));
            count += 1;
        }
        assert_eq!(count, 22);
        let mut v2 = 0;
        for strategy in strategies(&ctx, "zapret2")? {
            if strategy["custom"] == true {
                continue;
            }
            let Some(name) = strategy["source"]
                .as_str()
                .and_then(|v| v.split('"').nth(1))
            else {
                continue;
            };
            if !name.starts_with("general") {
                continue;
            }
            let id = strategy["id"].as_str().unwrap();
            let args = lines(&ctx, id, "zapret2")?;
            if upstream.join(name).exists() {
                let bat = fs::read_to_string(upstream.join(name))?;
                assert_eq!(port::parse_bat(&bat)?, args, "{name}");
            }
            assert!(args.iter().any(|s| s == "--name=GooglevideoWS"), "{id}");
            for arg in &args {
                if let Some((_, file)) = arg.split_once("@{ASSETS}/") {
                    assert!(dir.join("assets").join(file).is_file(), "{file}");
                }
            }
            for mode in ["disabled", "ws-disorder", "ws-disorder2", "ws-fake"] {
                let mut selected = args.clone();
                port::youtube_ws(&mut selected, mode)?;
                assert_eq!(
                    selected.iter().any(|s| s == "--name=GooglevideoWS"),
                    mode != "disabled"
                );
            }
            v2 += 1;
        }
        assert_eq!(v2, 24);
        Ok(())
    }

    #[test]
    fn catalog_and_editor_round_trip() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let ctx = Context::new(tmp.path().into());
        fs::create_dir_all(directory(&ctx, "zapret1", false))?;
        fs::write(
            directory(&ctx, "zapret1", false).join("base.txt"),
            format!("# name: Base\n# order: 10\n\n{SAMPLE}"),
        )?;
        let text = format!(
            "# name: Other\n# format: zapret2\n\n# Comment\r\n{}",
            SAMPLE.replace('\n', "  \r\n")
        );
        let saved = save(&ctx, None, " Alt  (v2) ", "Example\ntext", "zapret1", &text)?;
        assert_eq!(saved["id"], "my-alt-v2");
        assert_eq!(saved["name"], "Alt (v2)");
        assert_eq!(saved["desc"], "Example text");
        assert_eq!(saved["text"], format!("# Comment\n{SAMPLE}"));
        assert!(saved["warning"].is_null());
        let next = save(&ctx, None, "Alt v2", "", "zapret2", "--wf-tcp-out=80")?;
        assert_eq!(next["id"], "my-alt-v2-2");
        let index = strategies(&ctx, "zapret1")?;
        assert_eq!(index.len(), 3);
        assert_eq!(index[0]["id"], "base");
        assert_eq!(index[1]["runnable"], true);
        assert_eq!(index[2]["runnable"], false);
        assert_eq!(
            lines(&ctx, "my-alt-v2", "zapret1")?,
            SAMPLE.lines().collect::<Vec<_>>()
        );
        assert_eq!(lines(&ctx, "my-alt-v2", "zapret2")?[0], "--wf-tcp-out=443");
        assert!(lines(&ctx, "my-alt-v2-2", "zapret1").is_err());
        let command = argv(&["winws", "strategy-delete", "my-alt-v2"]);
        assert!(run(&ctx, &command, "zapret2")?.is_null());
        assert!(run(&ctx, &command, "zapret2").is_err());
        Ok(())
    }

    #[test]
    fn edit_protects_builtins_and_rejects_bad_names() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let ctx = Context::new(tmp.path().into());
        for id in [
            "general",
            "../file",
            "my-../file",
            "my-\\a",
            "my-x:y",
            "my- hi",
        ] {
            assert!(save(&ctx, Some(id), "Valid", "", "zapret1", SAMPLE).is_err());
            assert!(run(&ctx, &argv(&["winws", "strategy-delete", id]), "zapret1").is_err());
        }
        for text in ["#only\n", "bad line", "--x\0bad", "--x\rbad"] {
            assert!(save(&ctx, None, "Name", "", "zapret1", text).is_err());
        }
        for arg in [
            "--lua-init=bad",
            "--lua-i=@file",
            "--user=test",
            "--daemon",
            "--debug=file",
            "--pidfile=file",
            "--qnum=1",
        ] {
            assert!(engine_lines(&ctx, arg, "zapret2", "zapret2").is_err());
        }
        assert!(!ctx.data.exists());
        Ok(())
    }

    #[test]
    fn concurrent_new_strategies_get_distinct_ids() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let ctx = Context::new(tmp.path().into());
        let created = std::thread::scope(|scope| {
            let jobs: Vec<_> = (0..5)
                .map(|_| scope.spawn(|| save(&ctx, None, "Same", "", "zapret1", SAMPLE)))
                .collect();
            jobs.into_iter()
                .map(|job| job.join().unwrap())
                .collect::<Result<Vec<_>>>()
        })?;
        let mut ids: Vec<_> = created
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect();
        ids.sort_unstable();
        assert_eq!(
            ids,
            [
                "my-same",
                "my-same-2",
                "my-same-3",
                "my-same-4",
                "my-same-5"
            ]
        );
        assert_eq!(strategies(&ctx, "zapret1")?.len(), ids.len());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn linked_custom_strategy_folder_is_never_followed() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let ctx = Context::new(tmp.path().into());
        let target = ctx.root.join("outside");
        fs::create_dir_all(&ctx.data)?;
        fs::create_dir_all(&target)?;
        fs::write(target.join("my-existing.txt"), SAMPLE)?;
        std::os::unix::fs::symlink(&target, ctx.data.join("strategies"))?;
        assert!(save(&ctx, None, "New", "", "zapret1", SAMPLE).is_err());
        assert!(save(&ctx, Some("my-existing"), "Edit", "", "zapret1", SAMPLE).is_err());
        assert!(
            run(
                &ctx,
                &argv(&["winws", "strategy-delete", "my-existing"]),
                "zapret1"
            )
            .is_err()
        );
        assert!(strategies(&ctx, "zapret1")?.is_empty());
        assert_eq!(fs::read_to_string(target.join("my-existing.txt"))?, SAMPLE);
        assert_eq!(fs::read_dir(target)?.count(), 1);
        Ok(())
    }

    #[test]
    fn import_is_text_only_and_keeps_placeholder_semantics() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let ctx = Context::new(tmp.path().into());
        let file = tmp.path().join("sample.bat");
        fs::write(
            &file,
            "\u{feff}taskkill /IM winws.exe\r\nstart \"%BIN%winws.exe\" --wf-tcp=80,%GameFilterTCP% ^\r\n--filter-tcp=%GameFilterTCP% --ipset=\"%LISTS%ipset-all.txt\" --dpi-desync=fake --dpi-desync-fake-tls=\"C:\\My Dir\\name.bin\"\r\necho done",
        )?;
        let imported = run(
            &ctx,
            &argv(&["winws", "strategy-import", file.to_str().unwrap()]),
            "zapret2",
        )?;
        let expected = "--wf-tcp=80{GAME_TCP_WF}\n--filter-tcp={GAME_TCP}\n--ipset={LISTS}/ipset-all.txt\n--ipset={LISTS}/ipset-user.txt\n--dpi-desync=fake\n--dpi-desync-fake-tls=C:\\My Dir\\name.bin\n";
        assert_eq!(imported, json!({"format":"zapret1","text":expected}));
        assert!(!ctx.data.exists());
        fs::write(&file, expected)?;
        let saved = run(
            &ctx,
            &argv(&[
                "winws",
                "strategy-save",
                "Тест",
                file.to_str().unwrap(),
                "--desc",
                "Demo",
            ]),
            "zapret2",
        )?;
        assert_eq!(saved["id"], "my-strategy");
        let translated = lines(&ctx, "my-strategy", "zapret2")?;
        assert!(
            translated
                .iter()
                .any(|a| a == "--blob=name:@C:/My Dir/name.bin")
        );
        assert_eq!(
            translated
                .iter()
                .filter(|a| a.ends_with("ipset-user.txt"))
                .count(),
            1
        );
        Ok(())
    }
}
