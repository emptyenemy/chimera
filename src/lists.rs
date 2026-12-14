//! Shared domain lists. All writers take a file lock across read-modify-write,
//! snapshot the original and atomically replace it before notifying consumers.
mod apply;
mod parse;
mod render;
mod services;
mod watch;

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::PathBuf;

use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};

use crate::{Context, atomic_write, config};

pub use apply::{apply_changes, direct_changed};
pub use parse::{as_network, covered_by, normalize_entry, split_entries};
pub use render::render;
pub use watch::{Watcher, content_hash, mark_written};

const MODULES: &[&str] = &["proxy", "winws", "hosts"];
const INVALID_NAME: &str = "err.domains.list_names_may_contain_only_latin_letters_digits";

pub(crate) fn valid_name(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 251
        || matches!(name, "." | "..")
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
    {
        return false;
    }
    // A name like NUL.txt is a device on Windows, even with an extension.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    !matches!(stem.as_str(), "AUX" | "NUL" | "CON" | "PRN")
        && !matches!(
            stem.as_bytes(),
            [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9']
        )
}

fn directory(ctx: &Context) -> Result<PathBuf> {
    let dir = ctx.root.join("lists");
    ensure!(!dir.is_symlink(), "Invalid lists directory");
    #[cfg(windows)]
    if let Ok(meta) = dir.symlink_metadata() {
        use std::os::windows::fs::MetadataExt;
        // A junction can escape the portable application directory, too.
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "Invalid lists directory"
        );
    }
    Ok(dir)
}

pub fn path(ctx: &Context, name: &str) -> Result<PathBuf> {
    let name = name.trim();
    ensure!(valid_name(name), "{}", ctx.tr(INVALID_NAME));
    let path = directory(ctx)?.join(format!("{name}.txt"));
    match path.symlink_metadata() {
        Ok(meta) => ensure!(meta.is_file(), "Invalid list file: {name}"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(path)
}

fn files(ctx: &Context) -> Result<Vec<String>> {
    let mut names = vec![];
    let files = match fs::read_dir(directory(ctx)?) {
        Ok(files) => files,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(names),
        Err(e) => return Err(e.into()),
    };
    for file in files {
        let file = file?;
        let path = file.path();
        if path
            .extension()
            .is_some_and(|ext| ext == "txt" || (cfg!(windows) && ext.eq_ignore_ascii_case("txt")))
            && file.file_type()?.is_file()
            && let Some(name) = path.file_stem().and_then(|s| s.to_str())
        {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

pub fn available_lists(ctx: &Context) -> Result<Vec<String>> {
    Ok(files(ctx)?
        .into_iter()
        .filter(|name| valid_name(name))
        .collect())
}

fn read(ctx: &Context, name: &str) -> Result<Vec<u8>> {
    fs::read(path(ctx, name)?).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            let msg = ctx
                .tr("err.domains.list_was_not_found")
                .replace("{p0}", &format!("'{name}'"));
            anyhow::Error::new(error).context(msg)
        } else {
            error.into()
        }
    })
}

pub fn read_raw(ctx: &Context, name: &str) -> Result<String> {
    Ok(String::from_utf8(read(ctx, name)?)?
        .replace("\r\n", "\n")
        .replace('\r', "\n"))
}

pub fn load_list(ctx: &Context, name: &str) -> Result<Vec<String>> {
    Ok(parse::entries(&read_raw(ctx, name)?)
        .map(str::to_owned)
        .collect())
}

pub fn load_lists(ctx: &Context, names: &[String]) -> Result<Vec<String>> {
    let mut seen = HashSet::new();
    let mut all = vec![];
    for name in names {
        all.extend(
            load_list(ctx, name)?
                .into_iter()
                .filter(|item| seen.insert(item.clone())),
        );
    }
    Ok(all)
}

pub fn split_lists(ctx: &Context, names: &[String]) -> Result<(Vec<String>, Vec<String>)> {
    Ok(split_entries(&load_lists(ctx, names)?))
}

fn list_info(ctx: &Context, include_entries: bool) -> Result<Value> {
    let mut result = Vec::new();
    for name in available_lists(ctx)? {
        let entries = load_list(ctx, &name)?;
        let mut item = json!({"name": name, "count": entries.len()});
        if include_entries {
            item["entries"] = Value::from(entries);
        }
        result.push(item);
    }
    Ok(Value::Array(result))
}

pub fn list_index(ctx: &Context) -> Result<Value> {
    list_info(ctx, true)
}

pub fn validate_list(ctx: &Context, name: &str) -> Result<Value> {
    Ok(parse::validate(ctx, name.trim(), &read(ctx, name)?))
}

fn validate_lists(ctx: &Context, name: Option<&str>) -> Result<Value> {
    if let Some(name) = name {
        return Ok(json!({"lists": [validate_list(ctx, name)?]}));
    }
    let mut results = Vec::new();
    for name in files(ctx)? {
        // Do not trim an invalid filename into a different, valid list.
        let result = if valid_name(&name) {
            validate_list(ctx, &name).unwrap_or_else(|e| parse::invalid_file(&name, e.to_string()))
        } else {
            parse::invalid_file(&name, ctx.tr(INVALID_NAME))
        };
        results.push(result);
    }
    Ok(json!({"lists": results}))
}

fn lock(ctx: &Context) -> Result<File> {
    fs::create_dir_all(&ctx.data)?;
    let path = ctx.data.join(".lists.lock");
    ensure!(!path.is_symlink(), "Invalid lock file");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

fn ensure_available(ctx: &Context, name: &str) -> Result<PathBuf> {
    let target = path(ctx, name)?;
    ensure!(
        !target.try_exists()?,
        "{}",
        ctx.tr("err.domains.list_already_exists")
            .replace("{p0}", &format!("'{name}'"))
    );
    Ok(target)
}

fn create(ctx: &Context, name: &str) -> Result<Value> {
    let _lock = lock(ctx)?;
    save_locked(ctx, name, &format!("# {name}\n"), Expected::Missing, false)
}

fn conflict(ctx: &Context) -> &'static str {
    if ctx.lang == "en" {
        "The list has changed on disk. Reload it before saving."
    } else {
        "Список изменился на диске. Перед сохранением загрузите его заново."
    }
}

fn rename(ctx: &Context, old: &str, new: &str) -> Result<Value> {
    let _lock = lock(ctx)?;
    let bytes = read(ctx, old)?;
    let count = parse::entries(std::str::from_utf8(&bytes)?).count();
    let mut result = json!({"name": new, "count": count});
    if old != new {
        ensure_available(ctx, new)?;
        config::snapshot(ctx, MODULES, &[old, new], "auto")?;
        ensure!(read(ctx, old)? == bytes, "{}", conflict(ctx));
        fs::rename(path(ctx, old)?, ensure_available(ctx, new)?)?;
        mark_written(ctx, old, None);
        mark_written(ctx, new, Some(&bytes));
        let errors = apply::relink(ctx, old, Some(new));
        if !errors.is_empty() {
            result["apply_errors"] = Value::Array(errors);
        }
    }
    Ok(result)
}

fn delete(ctx: &Context, name: &str) -> Result<Value> {
    let _lock = lock(ctx)?;
    let target = path(ctx, name)?;
    if target.try_exists()? {
        let before = read(ctx, name)?;
        config::snapshot(ctx, MODULES, &[name], "auto")?;
        ensure!(read(ctx, name)? == before, "{}", conflict(ctx));
        fs::remove_file(target)?;
        mark_written(ctx, name, None);
    }
    Ok(json!({"apply_errors": apply::relink(ctx, name, None)}))
}

enum Expected<'a> {
    Any,
    Missing,
    Hash(&'a str),
}

fn save_locked(
    ctx: &Context,
    name: &str,
    text: &str,
    expected: Expected<'_>,
    live: bool,
) -> Result<Value> {
    let target = if matches!(expected, Expected::Missing) {
        ensure_available(ctx, name)?
    } else {
        path(ctx, name)?
    };
    let text = format!("{}\n", text.replace("\r\n", "\n").trim_end_matches('\n'));
    config::validate_list_text(&text).context(if ctx.lang == "en" {
        "A list must fit in a backup (2 MiB, 20,000 lines, no NUL bytes)."
    } else {
        "Список должен помещаться в резервную копию (до 2 МиБ и 20 000 строк, без нулевых байтов)."
    })?;
    let original = match fs::read(&target) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let conflict = conflict(ctx);
    if matches!(expected, Expected::Missing) {
        ensure!(original.is_none(), "{conflict}");
    }
    if let Expected::Hash(hash) = expected {
        ensure!(
            original
                .as_deref()
                .is_some_and(|bytes| content_hash(bytes) == hash),
            "{conflict}"
        );
    }
    if original.as_deref() != Some(text.as_bytes()) {
        config::snapshot(ctx, &[], &[name], "auto")?;
        // An external editor doesn't participate in our lock. Re-check the
        // original after the potentially slow snapshot operation.
        if let Some(before) = original {
            ensure!(fs::read(path(ctx, name)?)? == before, "{conflict}");
            atomic_write(&target, text.as_bytes())?;
        } else {
            let dir = directory(ctx)?;
            fs::create_dir_all(&dir)?;
            let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
            temp.write_all(text.as_bytes())?;
            temp.as_file().sync_all()?;
            temp.persist_noclobber(target)?;
        }
        mark_written(ctx, name, Some(text.as_bytes()));
    }
    let mut result = json!({"name": name, "count": parse::entries(&text).count()});
    if live {
        result["apply_errors"] = apply_changes(ctx, &[name.to_owned()])?;
    }
    Ok(result)
}

pub(crate) fn save_new(ctx: &Context, name: &str, text: &str) -> Result<Value> {
    let _lock = lock(ctx)?;
    save_locked(ctx, name.trim(), text, Expected::Missing, true)
}

pub fn save_raw(ctx: &Context, name: &str, text: &str) -> Result<Value> {
    let _lock = lock(ctx)?;
    save_locked(ctx, name.trim(), text, Expected::Any, true)
}

pub fn save_checked(ctx: &Context, name: &str, text: &str, previous: &str) -> Result<Value> {
    let _lock = lock(ctx)?;
    save_locked(
        ctx,
        name.trim(),
        text,
        Expected::Hash(&content_hash(previous.as_bytes())),
        true,
    )
}

fn edit(ctx: &Context, add: bool, name: &str, items: &[String], live: bool) -> Result<Value> {
    ensure!(
        !items.is_empty()
            && items
                .iter()
                .all(|s| !s.trim().is_empty() && !s.contains(['\n', '\r'])),
        "lists add/remove NAME ENTRY..."
    );
    let _lock = lock(ctx)?;
    let exists = path(ctx, name)?.try_exists()?;
    let input = if add && !exists {
        format!("# {name}\n")
    } else {
        read_raw(ctx, name)?
    };
    let (mut output, text) = if add {
        let mut seen: HashSet<_> = parse::entries(&input).map(str::to_lowercase).collect();
        let (added, skipped): (Vec<_>, Vec<_>) = items
            .iter()
            .map(|s| s.trim())
            .partition(|item| seen.insert(item.to_lowercase()));
        let updated = (!added.is_empty())
            .then(|| format!("{}\n{}", input.trim_end_matches('\n'), added.join("\n")));
        (
            json!({"name": name, "added": added, "skipped": skipped}),
            updated,
        )
    } else {
        let remove: HashSet<_> = items.iter().map(|s| s.trim().to_lowercase()).collect();
        let mut removed = vec![];
        let mut kept = vec![];
        for line in input.lines() {
            let entry = parse::entry(line);
            if remove.contains(&entry.to_lowercase()) {
                removed.push(entry);
            } else {
                kept.push(line);
            }
        }
        let updated = (!removed.is_empty()).then(|| kept.join("\n"));
        (json!({"name": name, "removed":removed}), updated)
    };
    if let Some(text) = text {
        let original = exists.then(|| content_hash(input.as_bytes()));
        let mut saved = save_locked(
            ctx,
            name,
            &text,
            original
                .as_deref()
                .map_or(Expected::Missing, Expected::Hash),
            live,
        )?;
        if saved["apply_errors"]
            .as_array()
            .is_some_and(|e| !e.is_empty())
        {
            output["apply_errors"] = saved["apply_errors"].take();
        }
    }
    Ok(output)
}

/// A closed SSH input stream is not a request to erase a list. Only an
/// explicitly chosen source (including --file -) may supply an empty list.
pub(crate) fn read_save_input(ctx: &Context, source: Option<&str>) -> Result<String> {
    const LIMIT: usize = 2 << 20;
    let reader: Box<dyn Read> = match source {
        None | Some("-") => Box::new(io::stdin()),
        Some(path) => Box::new(File::open(path)?),
    };
    let mut bytes = Vec::new();
    reader.take((LIMIT + 1) as u64).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= LIMIT,
        if ctx.lang == "en" {
            "List input exceeds 2 MiB"
        } else {
            "Размер списка превышает 2 МиБ"
        }
    );
    let text = String::from_utf8(bytes)?;
    ensure!(
        source.is_some() || !text.trim().is_empty(),
        if ctx.lang == "en" {
            "Empty stdin. List unchanged. To clear it, specify --file - with empty input."
        } else {
            "В stdin нет данных. Список не изменён. Для очистки укажите --file - с пустым вводом."
        }
    );
    Ok(text)
}

fn save_from_args(ctx: &Context, args: &[String], live: bool) -> Result<Value> {
    let usage = "lists save NAME [--file FILE] [--if-hash SHA256]";
    let (mut name, mut source, mut expected) = (None, None, None);
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if let Some(flag) = arg.strip_prefix("--") {
            let (flag, value) = match flag.split_once('=') {
                Some((flag, value)) => (flag, value),
                None => (flag, args.next().context(usage)?),
            };
            match flag {
                "file" if source.is_none() => source = Some(value),
                "if-hash" if expected.is_none() => expected = Some(value),
                _ => bail!(usage),
            }
        } else {
            ensure!(name.replace(arg.trim()).is_none(), "{usage}");
        }
    }
    let name = name.context(usage)?;
    path(ctx, name)?;
    let text = read_save_input(ctx, source)?;
    let _lock = lock(ctx)?;
    save_locked(
        ctx,
        name,
        &text,
        expected.map_or(Expected::Any, Expected::Hash),
        live,
    )
}

pub fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    dispatch(ctx, args, true)
}

/// A standalone CLI command can edit files but does not own live modules.
pub fn run_offline(ctx: &Context, args: &[String]) -> Result<Value> {
    dispatch(ctx, args, false)
}

fn dispatch(ctx: &Context, args: &[String], live: bool) -> Result<Value> {
    let command = args.get(1).map(String::as_str).unwrap_or("show");
    let params = args.get(2..).unwrap_or_default();
    let name = params.first().map(|s| s.trim());
    match (command, params) {
        ("find", [key]) => services::find(ctx, key),
        ("import-service", [key]) => services::import(ctx, key, live),
        ("show", []) => {
            let mut rows = list_info(ctx, false)?;
            if live {
                apply::annotate(ctx, &mut rows)?;
            }
            Ok(rows)
        }
        ("show", [name]) => {
            let text = read_raw(ctx, name)?;
            Ok(
                json!({"name": name.trim(), "content":text, "domains": parse::entries(&text).collect::<Vec<_>>()}),
            )
        }
        ("validate", [] | [_]) => validate_lists(ctx, name),
        ("apply" | "rename" | "delete", _) if !live => bail!("cli.err.not_running"),
        ("apply", [] | [_]) => {
            let names = match name {
                Some(name) => {
                    read_raw(ctx, name)?;
                    vec![name.to_owned()]
                }
                None => available_lists(ctx)?,
            };
            Ok(apply::refresh(ctx, &names))
        }
        ("create", [name]) => create(ctx, name.trim()),
        ("delete", [name]) => delete(ctx, name.trim()),
        ("rename", [old, new]) => rename(ctx, old.trim(), new.trim()),
        ("save", _) => save_from_args(ctx, params, live),
        ("add" | "remove", [name, items @ ..]) => {
            edit(ctx, command == "add", name.trim(), items, live)
        }
        _ => bail!("lists <show|create|save|delete|rename|add|remove|validate|apply> --help"),
    }
}

#[cfg(test)]
mod tests;
