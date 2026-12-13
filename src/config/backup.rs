//! Schema 1 private snapshots. A snapshot is invisible until all its entries,
//! including hashes and absence markers, have been written successfully.
use super::{
    state::{self, SECTIONS},
    verified,
};
use crate::{Context, ipc, lists};
use anyhow::{Result, anyhow, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub(super) const BAD: &str = "err.backup.invalid";
const LIMIT: usize = 2 * 1024 * 1024;
const MAX_SIZE: usize = 8 * 1024 * 1024;
const KEEP: usize = 10;
const MAX_LISTS: usize = 200;
static ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9]{8}-[0-9]{6}-[0-9]{3,8}-(import|restore|manual|auto)$").unwrap()
});

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Snapshot {
    pub id: String,
    pub created: String,
    pub states: BTreeMap<String, Value>,
    pub lists: BTreeMap<String, Option<String>>,
    pub complete: bool,
    pub legacy: bool,
    pub obsolete: bool,
}

impl Snapshot {
    pub fn sections(&self) -> Vec<&'static str> {
        SECTIONS
            .into_iter()
            .filter(|&sid| {
                self.states.contains_key(sid)
                    || (sid == "lists" && (self.complete || !self.lists.is_empty()))
            })
            .collect()
    }
    fn summary(&self) -> Value {
        json!({"id":self.id,"created_at":self.created,"kind":kind(&self.id),"sections":self.sections(),"valid":true,"error":null})
    }
}

pub(super) fn base(ctx: &Context) -> Result<PathBuf> {
    let path = ctx.data.join("backups");
    ensure!(!link(&path), "{BAD}");
    Ok(path)
}

pub(super) fn link(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Reject NTFS junctions and other reparse points as well.
        path.symlink_metadata()
            .is_ok_and(|m| m.file_attributes() & 0x400 != 0)
    }
    #[cfg(not(windows))]
    {
        path.is_symlink()
    }
}

pub(super) fn valid_id(id: &str) -> bool {
    ID.is_match(id)
}
pub(super) fn kind(id: &str) -> &str {
    id.rsplit('-').next().unwrap_or("")
}
pub(super) fn digest(raw: &[u8]) -> String {
    crate::hex(&Sha256::digest(raw))
}
pub(super) fn bounded_read(path: &Path) -> Result<Vec<u8>> {
    let meta = path.symlink_metadata()?;
    ensure!(
        !link(path) && meta.is_file() && meta.len() <= LIMIT as u64,
        "{BAD}"
    );
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    File::open(path)?
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LIMIT, "{BAD}");
    Ok(bytes)
}
fn decode(bytes: &[u8]) -> Result<&str> {
    Ok(std::str::from_utf8(
        bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes),
    )?)
}
pub(crate) fn validate_text(text: &str) -> Result<()> {
    ensure!(
        text.len() <= LIMIT && text.lines().count() <= 20000,
        "{BAD}"
    );
    // A user may be correcting invalid entries in the editor. Private history
    // must be able to preserve the original text, including inline spaces.
    ensure!(!text.contains('\0'), "{BAD}");
    Ok(())
}

pub(super) fn capture_state(ctx: &Context, sid: &str) -> Result<Value> {
    let raw = match sid {
        "config" => super::load(ctx)?,
        "filters" => state::read_filters(ctx)?,
        _ => {
            let mut path = ctx.data.join(state::filename(sid)?);
            ensure!(!link(&path), "{BAD}");
            if ctx.data == ctx.root.join("data")
                && !path.try_exists()?
                && let Some(legacy) = match sid {
                    "dns" => Some("modules/dns_providers.user.json"),
                    "hosts" => Some("modules/hosts/state.json"),
                    "telegram" => Some("modules/tgproxy/state.json"),
                    _ => None,
                }
            {
                path = ctx.root.join(legacy);
                ensure!(!link(&path), "{BAD}");
            }
            if path.try_exists()? {
                serde_json::from_str(decode(&bounded_read(&path)?)?)?
            } else if sid == "dns" {
                json!([])
            } else {
                json!({})
            }
        }
    };
    state::normalize(ctx, sid, &raw)
}

pub(super) fn capture(ctx: &Context, sections: &[&str], names: &[&str]) -> Result<Snapshot> {
    let mut out = Snapshot::default();
    let mut fields: BTreeSet<_> = sections.iter().copied().collect();
    if fields.contains("winws") {
        fields.extend(["config", "filters"]);
    }
    if fields.contains("hosts") {
        fields.insert("dns");
    }
    fields.remove("lists");
    for sid in fields {
        out.states.insert(sid.to_string(), capture_state(ctx, sid)?);
    }
    if !names.is_empty() {
        let available = lists::available_lists(ctx)?
            .into_iter()
            .map(|n| (n.to_ascii_lowercase(), n))
            .collect::<BTreeMap<_, _>>();
        let mut seen = BTreeSet::new();
        let mut total = 0;
        for &name in names {
            let folded = name.to_ascii_lowercase();
            if !seen.insert(folded.clone()) {
                continue;
            }
            ensure!(seen.len() <= MAX_LISTS, "{BAD}");
            let actual = available.get(&folded).map_or(name, String::as_str);
            let path = lists::path(ctx, actual)?;
            let content = if path.try_exists()? {
                let bytes = bounded_read(&path)?;
                total += bytes.len();
                ensure!(total <= MAX_SIZE, "{BAD}");
                let text = std::str::from_utf8(&bytes)?;
                validate_text(text)?;
                Some(text.to_owned())
            } else {
                None
            };
            out.lists.insert(actual.to_owned(), content);
        }
    }
    Ok(out)
}

pub(super) fn full(ctx: &Context) -> Result<Snapshot> {
    let names = lists::available_lists(ctx)?;
    let mut out = capture(
        ctx,
        &SECTIONS,
        &names.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    out.complete = true;
    Ok(out)
}

fn read_directory(dir: &Path) -> Result<BTreeMap<String, Vec<u8>>> {
    ensure!(!link(dir) && dir.is_dir(), "{BAD}");
    let mut files = BTreeMap::new();
    let mut size = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().into_string().map_err(|_| anyhow!(BAD))?;
        if name != "manifest.json" {
            state::section(&name)?;
        }
        let bytes = bounded_read(&entry.path())?;
        size += bytes.len();
        ensure!(
            size <= MAX_SIZE && files.len() < MAX_LISTS + state::FILES.len() + 1,
            "{BAD}"
        );
        files.insert(name, bytes);
    }
    Ok(files)
}

pub(super) fn load(ctx: &Context, id: &str) -> Result<Snapshot> {
    ensure!(valid_id(id), "{BAD}");
    let mut files = read_directory(&base(ctx)?.join(id))?;
    let mut out = Snapshot {
        id: id.to_owned(),
        ..Snapshot::default()
    };
    let entries = if let Some(raw) = files.remove("manifest.json") {
        let doc: Value = serde_json::from_str(decode(&raw)?)?;
        ensure!(doc["schema"] == 1 && doc["kind"] == kind(id), "{BAD}");
        out.complete = doc
            .get("complete_lists")
            .unwrap_or(&Value::Bool(false))
            .as_bool()
            .ok_or_else(|| anyhow!(BAD))?;
        ensure!(out.complete == (kind(id) == "manual"), "{BAD}");
        out.created = doc["created_at"]
            .as_str()
            .ok_or_else(|| anyhow!(BAD))?
            .to_owned();
        out.created.parse::<jiff::Timestamp>()?;
        doc["entries"]
            .as_array()
            .ok_or_else(|| anyhow!(BAD))?
            .clone()
    } else {
        ensure!(kind(id) == "import", "{BAD}");
        out.legacy = true;
        let local = jiff::civil::DateTime::strptime("%Y%m%d-%H%M%S", &id[..15])?;
        out.created = format!(
            "{:.0}",
            jiff::tz::TimeZone::system()
                .to_ambiguous_timestamp(local)
                .earlier()?
        );
        files
            .keys()
            .map(|name| json!({"name":name,"exists":true}))
            .collect()
    };
    let mut seen = BTreeSet::new();
    ensure!(
        !entries.is_empty() && entries.len() <= MAX_LISTS + state::FILES.len(),
        "{BAD}"
    );
    for item in entries {
        let name = item["name"].as_str().ok_or_else(|| anyhow!(BAD))?;
        let sid = state::section(name)?;
        ensure!(seen.insert(name.to_ascii_lowercase()), "{BAD}");
        let bytes = files.remove(name);
        ensure!(item["exists"].as_bool() == Some(bytes.is_some()), "{BAD}");
        let text = if let Some(raw) = bytes.as_deref() {
            ensure!(out.legacy || item["sha256"] == digest(raw), "{BAD}");
            Some(if sid == "lists" {
                std::str::from_utf8(raw)?
            } else {
                decode(raw)?
            })
        } else {
            None
        };
        if sid == "lists" {
            let list = &name[..name.len() - 4];
            lists::path(ctx, list)?;
            if let Some(text) = text {
                validate_text(text)?;
            }
            out.lists.insert(list.to_owned(), text.map(str::to_owned));
        } else {
            let value: Value = match text {
                Some(text) => serde_json::from_str(text)?,
                None => match sid {
                    "dns" => json!([]),
                    "hosts" | "proxy" | "winws" | "config" => json!({}),
                    _ => bail!("{BAD}"),
                },
            };
            out.obsolete |= sid == "config" && value.get("frontend").is_some();
            out.states
                .insert(sid.to_owned(), state::normalize(ctx, sid, &value)?);
        }
    }
    ensure!(
        files.is_empty()
            && out.lists.len() <= MAX_LISTS
            && (!out.complete || out.states.len() == state::FILES.len()),
        "{BAD}"
    );
    Ok(out)
}

fn ids(dir: &Path) -> Result<Vec<String>> {
    if !dir.try_exists()? {
        return Ok(vec![]);
    }
    let mut ids = vec![];
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if valid_id(&name) {
            ids.push(name);
        }
    }
    ids.sort_by(|a, b| {
        b[..15]
            .cmp(&a[..15])
            .then_with(|| sequence(b).cmp(&sequence(a)))
    });
    Ok(ids)
}
fn sequence(id: &str) -> usize {
    id.split('-')
        .nth(2)
        .and_then(|n| n.parse().ok())
        .unwrap_or_default()
}

pub(super) fn prune(ctx: &Context) -> Result<()> {
    let dir = base(ctx)?;
    let pinned = verified::pinned(ctx);
    for id in ids(&dir)?
        .into_iter()
        .filter(|id| Some(id) != pinned.as_ref())
        .skip(KEEP)
    {
        let path = dir.join(id);
        if path.is_dir() && !link(&path) {
            fs::remove_dir_all(path)?;
        }
    }
    Ok(())
}

// Local snapshots can contain server credentials. Use the same user-only
// permissions as the IPC token, including on shared Windows installations.
pub(super) fn private_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or_else(|| anyhow!(BAD))?;
    let mut file = ipc::private_file(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    if let Ok(folder) = File::open(dir) {
        let _ = folder.sync_all();
    }
    Ok(())
}

pub(super) fn publish(ctx: &Context, snap: &Snapshot, kind: &str) -> Result<Snapshot> {
    ensure!(
        matches!(kind, "auto" | "import" | "restore" | "manual")
            && snap.complete == (kind == "manual"),
        "{BAD}"
    );
    ensure!(
        !snap.sections().is_empty() && snap.lists.len() <= MAX_LISTS,
        "{BAD}"
    );
    let dir = base(ctx)?;
    fs::create_dir_all(&dir)?;
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let temp = builder.prefix(".snapshot-").tempdir_in(&dir)?;
    let mut entries = vec![];
    let mut size = 0;
    let mut add = |file: &str, bytes: Option<&[u8]>| -> Result<()> {
        state::section(file)?;
        let mut entry = json!({"name":file,"exists":bytes.is_some()});
        if let Some(raw) = bytes {
            size += raw.len();
            ensure!(raw.len() <= LIMIT && size <= MAX_SIZE - LIMIT, "{BAD}");
            private_write(&temp.path().join(file), raw)?;
            entry["sha256"] = json!(digest(raw));
        }
        entries.push(entry);
        Ok(())
    };
    for (sid, value) in &snap.states {
        add(
            state::filename(sid)?,
            Some(&serde_json::to_vec_pretty(value)?),
        )?;
    }
    for (name, text) in &snap.lists {
        add(&format!("{name}.txt"), text.as_deref().map(str::as_bytes))?;
    }
    let now = jiff::Timestamp::now();
    let manifest = json!({"schema":1,"kind":kind,"created_at":format!("{now:.0}"),
        "sections":snap.sections(),"entries":entries,"complete_lists":snap.complete});
    private_write(
        &temp.path().join("manifest.json"),
        &serde_json::to_vec_pretty(&manifest)?,
    )?;
    let stamp = now
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%Y%m%d-%H%M%S")
        .to_string();
    let mut seq = ids(&dir)?
        .iter()
        .filter(|id| id.starts_with(&stamp))
        .map(|id| sequence(id))
        .max()
        .unwrap_or(0)
        + 1;
    loop {
        let id = format!("{stamp}-{seq:03}-{kind}");
        ensure!(valid_id(&id), "{BAD}");
        let dest = dir.join(&id);
        match fs::rename(temp.path(), &dest) {
            Ok(()) => {
                return load(ctx, &id).inspect_err(|_| {
                    let _ = fs::remove_dir_all(&dest);
                });
            }
            Err(_) if dest.exists() => seq += 1,
            Err(e) => return Err(e.into()),
        }
    }
}

thread_local! {static SUSPENDED:Cell<bool>=const{Cell::new(false)};}
pub fn suspend_auto<T>(f: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            SUSPENDED.set(self.0);
        }
    }
    let _reset = Reset(SUSPENDED.replace(true));
    f()
}
pub fn snapshot(ctx: &Context, sections: &[&str], names: &[&str], kind: &str) -> Result<String> {
    if kind == "auto" && SUSPENDED.get() {
        return Ok(String::new());
    }
    let saved = capture(ctx, sections, names)
        .and_then(|s| publish(ctx, &s, kind))
        .map_err(|_| anyhow!(ctx.tr("err.backup.prepare_failed")))?;
    let _ = prune(ctx);
    Ok(saved.id)
}

pub fn automatic(
    ctx: &Context,
    sections: &[&str],
    names: &[&str],
    f: impl FnOnce() -> Result<Value>,
) -> Result<Value> {
    if SUSPENDED.get() {
        return f();
    }
    suspend_auto(|| {
        let before = capture(ctx, sections, names)
            .map_err(|_| anyhow!(ctx.tr("err.backup.prepare_failed")))?;
        let saved = publish(ctx, &before, "auto")
            .map_err(|_| anyhow!(ctx.tr("err.backup.prepare_failed")))?;
        let result = f();
        if capture(ctx, sections, names).is_ok_and(|after| after == before) {
            if let Ok(dir) = base(ctx) {
                let path = dir.join(saved.id);
                if !link(&path) {
                    let _ = fs::remove_dir_all(path);
                }
            }
        } else {
            let _ = prune(ctx);
        }
        result
    })
}

pub(super) fn manual(ctx: &Context) -> Result<Value> {
    let saved = full(ctx)
        .and_then(|s| publish(ctx, &s, "manual"))
        .map_err(|_| anyhow!(ctx.tr("err.backup.prepare_failed")))?;
    let _ = prune(ctx);
    Ok(saved.summary())
}

pub(super) fn list(ctx: &Context) -> Result<Value> {
    let pinned = verified::state(ctx);
    let mut result = vec![];
    for id in ids(&base(ctx)?)? {
        let mut summary = match load(ctx, &id) {
            Ok(snapshot) => snapshot.summary(),
            Err(_) => {
                json!({"id":id,"kind":kind(&id),"created_at":null,"sections":[],"valid":false,"error":ctx.tr(BAD).replace("{name}","manifest.json")})
            }
        };
        summary["verified"] = json!(summary["valid"] == true && pinned["backup"]["id"] == id);
        result.push(summary);
    }
    Ok(Value::Array(result))
}
