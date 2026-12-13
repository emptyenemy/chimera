//! Polling works across Windows and Linux, including network-mounted lists.
//! A writer may save in several passes: settle only after two stable scans.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use sha2::{Digest, Sha256};

use super::{apply, available_lists, path};
use crate::Context;

struct Own {
    hash: Option<String>,
    at: Instant,
}
const TTL: Duration = Duration::from_secs(10);
static OWN: LazyLock<Mutex<HashMap<PathBuf, Own>>> = LazyLock::new(Default::default);

/// Compare bytes independently of Windows / Unix end-of-line conventions.
pub fn content_hash(data: &[u8]) -> String {
    let mut sha = Sha256::new();
    let mut start = 0;
    for (offset, pair) in data.windows(2).enumerate() {
        if pair == b"\r\n" {
            sha.update(&data[start..offset]);
            start = offset + 1;
        }
    }
    sha.update(&data[start..]);
    crate::hex(&sha.finalize())
}

fn key(name: &str) -> String {
    if cfg!(windows) {
        name.to_ascii_lowercase()
    } else {
        name.to_owned()
    }
}

/// Mark *after* a successful atomic write. The watcher still detects a new
/// external edit made between this call and its next poll.
pub fn mark_written(ctx: &Context, name: &str, bytes: Option<&[u8]>) {
    if !super::valid_name(name) {
        return;
    }
    let hash = bytes.map(content_hash);
    let mut own = OWN.lock().unwrap_or_else(|e| e.into_inner());
    own.retain(|_, entry| entry.at.elapsed() <= TTL);
    own.insert(
        ctx.root.join("lists").join(key(name)),
        Own {
            hash,
            at: Instant::now(),
        },
    );
}

fn own_write(ctx: &Context, name: &str, hash: Option<&str>) -> Option<bool> {
    OWN.lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&ctx.root.join("lists").join(key(name)))
        .filter(|entry| entry.at.elapsed() <= TTL)
        .map(|entry| entry.hash.as_deref() == hash)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Signature(SystemTime, u64);
fn signature(ctx: &Context, name: &str) -> Result<Signature> {
    let meta = path(ctx, name)?.symlink_metadata()?;
    Ok(Signature(meta.modified()?, meta.len()))
}

struct FileState {
    name: String,
    signature: Signature,
    hash: String,
}

#[derive(Default)]
pub struct Watcher {
    known: BTreeMap<String, FileState>,
    pending: BTreeMap<String, Option<Signature>>,
}

impl Watcher {
    /// Read-only baseline. Never apply or log existing files on startup.
    pub fn new(ctx: &Context) -> Result<Self> {
        let mut watcher = Watcher::default();
        for name in available_lists(ctx)? {
            let signature = signature(ctx, &name)?;
            let hash = content_hash(&super::read(ctx, &name)?);
            watcher.known.insert(
                key(&name),
                FileState {
                    name,
                    signature,
                    hash,
                },
            );
        }
        Ok(watcher)
    }

    pub fn poll(&mut self, ctx: &Context) -> Result<()> {
        let _guard = crate::mutation_lock().lock();
        // Abort on a failed scan instead of mistaking an I/O error for deletion.
        let mut current = BTreeMap::new();
        for name in available_lists(ctx)? {
            let sig = signature(ctx, &name)?;
            current.insert(key(&name), (name, sig));
        }
        let keys: BTreeSet<_> = current
            .keys()
            .chain(self.known.keys())
            .chain(self.pending.keys())
            .cloned()
            .collect();
        for key in keys {
            let state = current.get(&key);
            let sig = state.map(|(_, sig)| *sig);
            if sig == self.known.get(&key).map(|file| file.signature) {
                self.pending.remove(&key);
                continue;
            }
            if self.pending.get(&key) != Some(&sig) {
                self.pending.insert(key, sig);
                continue;
            }
            if let Some((name, signature_before)) = state {
                let Ok(bytes) = super::read(ctx, name) else {
                    continue;
                };
                let hash = content_hash(&bytes);
                let Ok(after) = signature(ctx, name) else {
                    continue;
                };
                if after != *signature_before {
                    self.pending.insert(key, Some(after));
                    continue;
                }
                self.pending.remove(&key);
                let previous = self.known.insert(
                    key,
                    FileState {
                        name: name.clone(),
                        signature: after,
                        hash: hash.clone(),
                    },
                );
                // An external revert can restore the old hash before we ever
                // see our own write. Compare to the last applied version first.
                if own_write(ctx, name, Some(&hash))
                    .unwrap_or_else(|| previous.as_ref().is_some_and(|p| p.hash == hash))
                {
                    continue;
                }
                let verb = if previous.is_some() { "edit" } else { "create" };
                let errors = apply::refresh(ctx, std::slice::from_ref(name));
                record(
                    ctx,
                    verb,
                    name,
                    errors["apply_errors"].as_array().is_some_and(Vec::is_empty),
                );
            } else {
                self.pending.remove(&key);
                if let Some(previous) = self.known.remove(&key)
                    && own_write(ctx, &previous.name, None) != Some(true)
                {
                    let errors = apply::relink(ctx, &previous.name, None);
                    record(ctx, "delete", &previous.name, errors.is_empty());
                }
            }
        }
        Ok(())
    }
}

fn record(ctx: &Context, verb: &str, name: &str, success: bool) {
    let log = ctx.data.join("changes.log");
    if log.is_symlink() || fs::create_dir_all(&ctx.data).is_err() {
        return;
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log) {
        let time = jiff::ZonedDateTime::now()
            .strftime("%Y-%m-%d %H:%M:%S")
            .to_string();
        let status = if success { "ok" } else { "error" };
        let _ = writeln!(file, "{time}\tfile\tlists {verb} {name}\t{status}");
    }
}
