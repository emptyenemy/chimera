//! A signed .app must stay read-only. Copy factory resources to Application
//! Support on first use, then update only unchanged files on a bundle upgrade.
use super::{MANIFEST, files};
use crate::read_json;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use anyhow::Context as _;
use anyhow::{Result, ensure};
use serde_json::Value;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::path::PathBuf;
use std::{collections::BTreeMap, fs, path::Path};

#[cfg(target_os = "macos")]
pub(crate) fn application_root(exe_dir: &Path) -> Result<PathBuf> {
    let Some(contents) = exe_dir.parent() else {
        return Ok(exe_dir.into());
    };
    if !exe_dir.ends_with("Contents/MacOS")
        || !contents
            .parent()
            .is_some_and(|s| s.extension().is_some_and(|ext| ext == "app"))
    {
        return Ok(exe_dir.into());
    }
    let root = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .context("Missing macOS home directory")?
        .join("Library/Application Support/Chimera");
    seed(&contents.join("Resources/Chimera"), &root)?;
    Ok(root)
}

#[cfg(target_os = "linux")]
pub(crate) fn application_root(exe_dir: &Path) -> Result<PathBuf> {
    let Some(appdir) = std::env::var_os("APPDIR").map(PathBuf::from) else {
        return Ok(exe_dir.into());
    };
    if !appdir.is_absolute() || appdir.join("usr/bin") != exe_dir {
        return Ok(exe_dir.into());
    }
    let root = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|s| s.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|s| s.is_absolute())
                .map(|s| s.join(".local/share"))
        })
        .context("Missing data directory")?
        .join("chimera");
    seed(&appdir.join("usr/lib/chimera/defaults"), &root)?;
    Ok(root)
}

fn seed(resources: &Path, root: &Path) -> Result<()> {
    ensure!(
        !root.is_symlink() && !resources.is_symlink(),
        "Invalid bundle or profile"
    );
    let manifest = fs::read_to_string(resources.join(MANIFEST))?;
    let signature = super::digest(
        format!(
            "{}:{}:{}",
            super::VERSION,
            manifest,
            files::file_digest(&resources.join("data-manifest.json"))?
        )
        .as_bytes(),
    );
    fs::create_dir_all(root)?;
    let lockfile = files::target(root, ".bundle.lock")?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lockfile)?;
    lock.lock()?;
    let marker = files::target(root, ".bundle.json")?;
    let previous = read_json(&marker, Value::Null)?;
    if previous["revision"] == signature {
        return Ok(());
    }
    let mut stamps = BTreeMap::new();
    let tx = files::Transaction::new(root)?;
    tx.commit(|tx| {
        for rel in manifest
            .lines()
            .filter(|s| !s.is_empty() && *s != "chimera")
        {
            ensure!(
                files::safe_name(rel) && !files::reserved(rel) && !rel.starts_with('.'),
                "Unexpected bundle file"
            );
            let from = files::target(resources, rel)?;
            let to = files::target(root, rel)?;
            let hash = files::file_digest(&from)?;
            let old = previous["files"].get(rel).and_then(Value::as_str);
            let current = if to.try_exists()? {
                Some(files::file_digest(&to)?)
            } else {
                None
            };
            let user_file = rel.starts_with("lists/")
                || rel.ends_with("-user.txt")
                || rel.starts_with("strategies/assets/ACTIVE_");
            let changed = current.as_deref() != Some(&hash);
            let replace = !user_file || current.as_deref() == old;
            if changed && replace {
                tx.change(&to, Some(&fs::read(from)?), false)?;
            }
            stamps.insert(rel, hash);
        }
        let state = serde_json::json!({"revision":signature,"files":stamps});
        tx.change(&marker, Some(&serde_json::to_vec(&state)?), false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bundle_updates_preserve_edited_and_deleted_lists() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("app");
        let profile = dir.path().join("user");
        fs::create_dir_all(source.join("lists"))?;
        fs::write(
            source.join(MANIFEST),
            "chimera\ndata-manifest.json\nlists/foo.txt\nlists/bar.txt\n",
        )?;
        fs::write(source.join("data-manifest.json"), "1")?;
        for file in ["lists/foo.txt", "lists/bar.txt"] {
            fs::write(source.join(file), "old")?;
        }
        seed(&source, &profile)?;
        fs::write(profile.join("lists/foo.txt"), "custom")?;
        fs::remove_file(profile.join("lists/bar.txt"))?;
        fs::write(source.join("data-manifest.json"), "2")?;
        seed(&source, &profile)?;
        assert_eq!(fs::read_to_string(profile.join("lists/foo.txt"))?, "custom");
        assert!(!profile.join("lists/bar.txt").exists());
        assert_eq!(fs::read_to_string(profile.join("data-manifest.json"))?, "2");
        Ok(())
    }
}
