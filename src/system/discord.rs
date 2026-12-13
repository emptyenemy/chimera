//! Never close running clients. Only remove the three rebuildable cache
//! directories, leaving profiles, sessions and arbitrary links untouched.
use crate::Context;
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const VARIANTS: [(&str, &str); 4] = [
    ("discord", "Discord"),
    ("discordptb", "Discord PTB"),
    ("discordcanary", "Discord Canary"),
    ("discorddevelopment", "Discord Development"),
];
const CACHES: [&str; 3] = ["Cache", "Code Cache", "GPUCache"];

fn processes() -> Result<HashSet<String>> {
    let mut system = System::new()?;
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .without_tasks()
            .with_exe(UpdateKind::Always),
    );
    ensure!(
        !system.processes().is_empty(),
        "Could not check running applications"
    );
    let mut names = HashSet::new();
    for p in system.processes().values() {
        for raw in [Some(p.name()), p.exe().and_then(Path::file_name)]
            .into_iter()
            .flatten()
        {
            let lower = raw.to_string_lossy().to_ascii_lowercase();
            names.insert(lower.trim_end_matches(".exe").to_owned());
        }
    }
    Ok(names)
}

fn real_directory(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                // Reparse points include NTFS junctions.
                if meta.file_attributes() & 0x400 != 0 {
                    return Ok(false);
                }
            }
            Ok(meta.is_dir() && !meta.is_symlink())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn size(path: &Path) -> io::Result<u64> {
    let mut stack = vec![path.to_owned()];
    let mut bytes = 0;
    while let Some(dir) = stack.pop() {
        for item in fs::read_dir(dir)? {
            let item = item?;
            let attr = item.file_type()?;
            if attr.is_file() {
                bytes += item.metadata()?.len();
            } else if attr.is_dir() && real_directory(&item.path())? {
                stack.push(item.path());
            }
        }
    }
    Ok(bytes)
}

fn clear_in(
    ctx: &Context,
    locations: &[(PathBuf, usize)],
    running: impl FnOnce() -> Result<HashSet<String>>,
) -> Result<Value> {
    let mut found = Vec::new();
    for (root, count) in locations {
        for &(name, label) in VARIANTS.iter().take(*count) {
            let dir = root.join(name);
            if real_directory(&dir)? && !found.iter().any(|(_, _, p)| p == &dir) {
                found.push((name, label, dir));
            }
        }
    }
    if found.is_empty() {
        return Ok(
            json!({"cleared":[],"freed_bytes":0,"note":ctx.tr("msg.modules.discord.no_installed_discord_found")}),
        );
    }
    let active = running()?;
    let blocked = found
        .iter()
        .filter_map(|(name, label, _)| active.contains(*name).then_some(*label))
        .collect::<Vec<_>>();
    if !blocked.is_empty() {
        bail!(
            "{}{}{}",
            ctx.tr("msg.modules.discord.close"),
            blocked.join(", "),
            ctx.tr("msg.modules.discord.before_clearing_the_cache")
        );
    }
    let mut cleared = Vec::new();
    let mut total = 0;
    for (_, label, dir) in found {
        let mut dirs = Vec::new();
        let mut freed = 0;
        for sub in CACHES {
            let path = dir.join(sub);
            if real_directory(&path)? {
                let bytes = size(&path)?;
                fs::remove_dir_all(&path)?;
                freed += bytes;
                dirs.push(sub);
            }
        }
        total += freed;
        cleared.push(json!({"name":label,"freed_bytes":freed,"cleared_dirs":dirs}));
    }
    Ok(json!({"cleared":cleared,"freed_bytes":total}))
}

pub(super) fn clear(ctx: &Context) -> Result<Value> {
    #[cfg(target_os = "macos")]
    let locations = [(super::unix::home()?.join("Library/Application Support"), 4)];
    #[cfg(target_os = "linux")]
    let locations = [
        (super::unix::config_home()?, 4),
        (
            super::unix::home()?.join(".var/app/com.discordapp.Discord/config"),
            1,
        ),
    ];
    #[cfg(windows)]
    let locations = [(
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or_else(|| {
                anyhow::anyhow!(ctx.tr("err.discord.appdata_is_not_set_is_this_windows"))
            })?,
        4,
    )];
    clear_in(ctx, &locations, processes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn running_variant_aborts_whole_batch_then_only_cache_is_removed() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let ctx = Context::new(root.to_owned());
        let locations = [(root.to_owned(), 4)];
        assert_eq!(
            clear_in(&ctx, &locations, || panic!())?["cleared"],
            json!([])
        );
        for (dir, _) in &VARIANTS[..2] {
            let path = root.join(dir);
            for name in ["GPUCache", "Cache", "Code Cache", "Local Storage"] {
                fs::create_dir_all(path.join(name))?;
                fs::write(path.join(name).join("item"), b"abc")?;
            }
        }
        assert!(
            clear_in(&ctx, &locations, || Ok(HashSet::from(
                ["discordptb".into()]
            )))
            .is_err()
        );
        assert!(clear_in(&ctx, &locations, || bail!("check failed")).is_err());
        assert!(root.join("discord/Cache/item").exists());
        let report = clear_in(&ctx, &locations, || Ok(HashSet::new()))?;
        assert_eq!(report["freed_bytes"], 18);
        assert!(root.join("discord/Local Storage/item").is_file());
        assert!(!root.join("discordptb/Code Cache").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_not_cache_directories() -> Result<()> {
        use std::os::unix::fs::symlink;
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let ctx = Context::new(root.to_owned());
        fs::create_dir_all(root.join("private/Cache"))?;
        fs::create_dir(root.join("discord"))?;
        fs::write(root.join("private/Cache/item"), b"1")?;
        symlink(root.join("private"), root.join("discordptb"))?;
        symlink(root.join("private/Cache"), root.join("discord/Cache"))?;
        assert_eq!(
            clear_in(&ctx, &[(root.to_owned(), 4)], || Ok(HashSet::new()))?["freed_bytes"],
            0
        );
        assert!(root.join("private/Cache/item").is_file());
        assert!(root.join("discord/Cache").is_symlink());
        Ok(())
    }
}
