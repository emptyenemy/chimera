use anyhow::{Context as _, Result};
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};
pub(super) fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .context("HOME is not set")
}
#[cfg(target_os = "linux")]
pub(super) fn config_home() -> Result<PathBuf> {
    match env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        Some(dir) => Ok(dir),
        None => Ok(home()?.join(".config")),
    }
}

pub(super) fn decode(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub(super) fn link_action(link: &Path, exe: &Path, action: &str) -> Result<bool> {
    let same_target = link.canonicalize().is_ok_and(|dest| dest == exe);
    // A copy installed directly in ~/.local/bin already works. Never unlink
    // the executable itself in response to a request to remove a shortcut.
    if same_target && !link.is_symlink() {
        return Ok(action == "show");
    }
    let owned = same_target && link.is_symlink();
    match action {
        "show" => Ok(owned),
        "add" if !owned => {
            fs::create_dir_all(link.parent().context("Missing link parent")?)?;
            // symlink() never overwrites a foreign launcher, even a dangling one.
            symlink(exe, link)?;
            Ok(true)
        }
        "remove" if owned => {
            fs::remove_file(link)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub(super) fn path(exe: &Path, action: &str) -> Result<bool> {
    link_action(
        &home()?.join(".local/bin/chimera"),
        &exe.canonicalize()?,
        action,
    )
}

pub(super) fn path_details(mut data: Value) -> Result<Value> {
    let bin = home()?.join(".local/bin");
    data["launcher"] = json!(bin.join("chimera"));
    data["bin_on_path"] =
        json!(env::var_os("PATH").is_some_and(|value| env::split_paths(&value).any(|p| p == bin)));
    Ok(data)
}
