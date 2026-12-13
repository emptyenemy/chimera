//! Release files are always addressed relative to the portable installation.
//! Reject aliasing (including Windows names) before writing any file.
use super::{MANIFEST, VERSION, data, digest};
use anyhow::{Context as _, Result, bail, ensure};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Cursor, ErrorKind, Read};
use std::path::{Path, PathBuf};

pub(super) type Files = BTreeMap<String, Vec<u8>>;

fn safe_segment(segment: &str) -> bool {
    if segment.is_empty()
        || segment.ends_with(['.', ' '])
        || segment.contains(['\\', ':', '"', '<', '>', '|', '?', '*'])
        || segment.chars().any(char::is_control)
    {
        return false;
    }
    let base = segment
        .split('.')
        .next()
        .unwrap()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(&*base, "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$")
        && !((base.starts_with("COM") || base.starts_with("LPT"))
            && base.len() == 4
            && base.as_bytes()[3].is_ascii_digit())
}

pub(super) fn safe_name(rel: &str) -> bool {
    rel.split('/').all(safe_segment)
}

pub(super) fn target(root: &Path, rel: &str) -> Result<PathBuf> {
    ensure!(safe_name(rel), "Invalid release path");
    let mut dst = root.to_owned();
    for segment in rel.split('/') {
        dst.push(segment);
        match dst.symlink_metadata() {
            Ok(meta) => {
                ensure!(
                    !meta.is_symlink(),
                    "Refusing to follow symlink {}",
                    dst.display()
                );
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    ensure!(
                        meta.file_attributes() & 0x400 == 0,
                        "Refusing reparse point"
                    );
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(dst)
}

pub(super) fn file_digest(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut sha = Sha256::new();
    let mut file = fs::File::open(path)?;
    let mut chunk = [0; 16384];
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        sha.update(&chunk[..n]);
    }
    Ok(crate::hex(&sha.finalize()))
}

pub(super) fn unpack(body: &[u8], max: u64) -> Result<Files> {
    let mut zip = zip::ZipArchive::new(Cursor::new(body))?;
    // ZipArchive indexes entries by name and silently merges identical names.
    // Our small archives never need ZIP64, so the EOCD entry count must be exact.
    let end = body
        .len()
        .checked_sub(22 + zip.comment().len())
        .context("Missing ZIP footer")?;
    let footer = &body[end..];
    let entries = u16::from_le_bytes([footer[10], footer[11]]);
    ensure!(
        &footer[..4] == b"PK\x05\x06" && usize::from(entries) == zip.len(),
        "Duplicate or invalid ZIP entries"
    );
    let mut files = BTreeMap::new();
    let mut names = BTreeSet::new();
    let mut remaining = max;
    ensure!(zip.len() <= 16_384, "Too many archive entries");
    for idx in 0..zip.len() {
        let entry = zip.by_index(idx)?;
        let name = std::str::from_utf8(entry.name_raw())?.to_owned();
        ensure!(!entry.is_symlink(), "Unexpected link in archive");
        if entry.is_dir() {
            ensure!(
                safe_name(name.trim_end_matches('/')),
                "Invalid archive directory"
            );
            continue;
        }
        ensure!(
            safe_name(&name) && names.insert(name.to_lowercase()),
            "Invalid or duplicate archive path"
        );
        ensure!(entry.size() <= remaining, "Archive too large");
        let mut bytes = Vec::new();
        entry.take(remaining + 1).read_to_end(&mut bytes)?;
        remaining = remaining
            .checked_sub(bytes.len() as u64)
            .context("Archive too large")?;
        files.insert(name, bytes);
    }
    Ok(files)
}

pub(super) fn reserved(rel: &str) -> bool {
    matches!(
        rel.to_ascii_lowercase().split('/').next().unwrap(),
        "data" | "config.json" | "bin" | ".git"
    ) || rel.starts_with(".chimera-update-")
}

/// Both manifests use portable '/' paths, including on Windows.
pub fn write_manifests(root: &Path, data_version: &str) -> Result<()> {
    fn scan(root: &Path, dir: &Path, files: &mut BTreeSet<String>) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let item = entry?;
            let path = item.path();
            let rel = path
                .strip_prefix(root)?
                .to_str()
                .context("Non-UTF8 filename")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            ensure!(
                !reserved(&rel) && safe_name(&rel),
                "Unexpected package entry {rel}"
            );
            if item.file_type()?.is_dir() {
                scan(root, &path, files)?;
            } else {
                ensure!(item.file_type()?.is_file(), "Unsupported file {rel}");
                if rel != MANIFEST {
                    files.insert(rel);
                }
            }
        }
        Ok(())
    }
    ensure!(
        data::version_key(data_version).is_some(),
        "Invalid data version"
    );
    let mut files = BTreeSet::new();
    scan(root, root, &mut files)?;
    let mut hashes = BTreeMap::new();
    for name in &files {
        if data::is_data_path(name) {
            hashes.insert(name, digest(&fs::read(root.join(name))?));
        }
    }
    crate::write_json(
        &root.join(data::SHIPPED),
        &serde_json::json!({
            "schema":1,"version":data_version,"files":hashes,"rust_version":VERSION,"rust_asset":super::asset_name(VERSION)
        }),
    )?;
    files.insert(data::SHIPPED.into());
    let mut text = String::new();
    for name in files {
        text.push_str(&name);
        text.push('\n');
    }
    crate::atomic_write(&root.join(MANIFEST), text.as_bytes())
}

/// A failed write must also roll back additions and restore every previous version.
/// Backup files are private copies, never links to a mutable live installation.
pub(super) struct Transaction {
    dir: tempfile::TempDir,
    prepared: BTreeMap<PathBuf, Option<PathBuf>>,
    applied: Vec<(PathBuf, Option<PathBuf>)>,
}

impl Transaction {
    pub fn new(parent: &Path) -> Result<Self> {
        Ok(Self {
            dir: tempfile::Builder::new()
                .prefix(".chimera-update-")
                .tempdir_in(parent)?,
            prepared: BTreeMap::new(),
            applied: vec![],
        })
    }
    pub fn backup(&mut self, path: &Path) -> Result<()> {
        let backup = if path.try_exists()? {
            let dst = self
                .dir
                .path()
                .join((self.applied.len() + self.prepared.len()).to_string());
            fs::copy(path, &dst)?;
            Some(dst)
        } else {
            None
        };
        self.prepared.insert(path.into(), backup);
        Ok(())
    }
    pub fn change(&mut self, path: &Path, bytes: Option<&[u8]>, executable: bool) -> Result<()> {
        // The helper may wait for a long-running host to quit. Re-check the
        // backed-up version before replacing it, including previously absent files.
        match self.prepared.get(path) {
            Some(Some(saved)) => ensure!(
                file_digest(saved)? == file_digest(path)?,
                "File changed while updating: {}",
                path.display()
            ),
            Some(None) => ensure!(
                !path.try_exists()?,
                "New file appeared while updating: {}",
                path.display()
            ),
            None => self.backup(path)?,
        }
        let backup = self.prepared.remove(path).context("Missing backup")?;
        if let Some(content) = bytes {
            crate::atomic_write(path, content)?;
        } else if backup.is_some() {
            fs::remove_file(path)?;
        } else {
            return Ok(());
        }
        self.applied.push((path.to_owned(), backup));
        #[cfg(unix)]
        if executable {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        }
        #[cfg(not(unix))]
        let _ = executable;
        Ok(())
    }
    pub fn commit(mut self, action: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        if let Err(failure) = action(&mut self) {
            let mut failed = false;
            for (dst, backup) in self.applied.iter().rev() {
                let result: Result<()> = (|| {
                    if let Some(src) = backup {
                        let perm = fs::metadata(src)?.permissions();
                        crate::atomic_write(dst, &fs::read(src)?)?;
                        fs::set_permissions(dst, perm)?;
                    } else {
                        fs::remove_file(dst)?;
                    }
                    Ok(())
                })();
                if result.is_err() {
                    failed = true;
                }
            }
            if failed {
                bail!(
                    "{failure:#}. Incomplete rollback. Backup: {}",
                    self.dir.keep().display()
                );
            }
            return Err(failure);
        }
        Ok(())
    }
}
