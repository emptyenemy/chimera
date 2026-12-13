use super::{Output, execute, path_str};
use crate::{Context, atomic_write};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};

const UNIT: &str = "chimera-background.service";
const ENTRY: &str = "autostart/io.github.emptyenemy.chimera.desktop";
const DESKTOP_HEADER: &str = "[Desktop Entry]\nType=Application\nName=Chimera\n";
const UNIT_HEADER: &str = "[Unit]\nDescription=Chimera background process\n";

use super::unix::config_home;
#[cfg(test)]
use super::unix::link_action;
pub(super) use super::unix::{decode, path};
fn desktop_quote(arg: &str) -> String {
    // First Exec field quoting, then desktop-entry string escaping.
    let mut quoted = String::new();
    for c in arg.chars() {
        match c {
            '"' | '`' | '$' | '\\' => quoted.push('\\'),
            '%' => quoted.push('%'),
            _ => {}
        }
        quoted.push(c);
    }
    format!("\"{}\"", quoted.replace('\\', "\\\\"))
}

fn desktop_entry(exe: &Path, root: &Path) -> Result<String> {
    Ok(format!(
        "{DESKTOP_HEADER}Exec={} \"--root\" {} \"--headless\"\n",
        desktop_quote(path_str(exe)?),
        desktop_quote(path_str(root)?)
    ))
}

fn owned_file(path: &Path, header: &str) -> Result<Option<String>> {
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(meta.is_file(), "Refusing to overwrite {}", path.display());
            let text = fs::read_to_string(path)?;
            ensure!(
                text.starts_with(header),
                "Unrecognized launcher {}",
                path.display()
            );
            Ok(Some(text))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn update_entry(path: &Path, desired: &str, enabled: Option<bool>) -> Result<bool> {
    let current = owned_file(path, DESKTOP_HEADER)?;
    if enabled == Some(false) {
        if current.is_some() {
            fs::remove_file(path)?;
        }
        return Ok(false);
    }
    if current.is_none() && enabled.is_none() {
        return Ok(false);
    }
    if current.as_deref() == Some(desired) {
        return Ok(false);
    }
    // Preserve a user's explicit Hidden=true or other desktop overrides.
    if enabled.is_none() && current.as_ref().is_some_and(|s| s.lines().count() != 4) {
        return Ok(false);
    }
    atomic_write(path, desired.as_bytes())?;
    Ok(true)
}

pub(super) fn refresh_autostart(ctx: &Context) -> Result<bool> {
    update_entry(
        &config_home()?.join(ENTRY),
        &desktop_entry(&env::current_exe()?, &ctx.root)?,
        None,
    )
}

pub(super) fn autostart(ctx: &Context, enabled: Option<bool>) -> Result<Value> {
    let path = config_home()?.join(ENTRY);
    if let Some(value) = enabled {
        update_entry(
            &path,
            &desktop_entry(&env::current_exe()?, &ctx.root)?,
            Some(value),
        )?;
    }
    let enabled = owned_file(&path, DESKTOP_HEADER)?
        .is_some_and(|s| !s.lines().any(|l| l.trim() == "Hidden=true"));
    Ok(json!({"enabled":enabled,"supported":true}))
}

fn unit_quote(path: &Path) -> Result<String> {
    let escaped = path_str(path)?
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    Ok(format!("\"{escaped}\""))
}

fn unit(exe: &Path, root: &Path) -> Result<String> {
    Ok(format!(
        "{UNIT_HEADER}[Service]\nExecStart={} --root {} service run\n[Install]\nWantedBy=default.target\n",
        unit_quote(exe)?,
        unit_quote(root)?
    ))
}

fn unit_path() -> Result<PathBuf> {
    Ok(config_home()?.join("systemd/user").join(UNIT))
}

fn systemctl(args: &[&str], timeout: u64) -> Result<Output> {
    execute(
        Command::new("systemctl")
            .args(["--user", "--no-pager"])
            .args(args),
        timeout,
    )
}

fn manage(args: &[&str]) -> Result<()> {
    systemctl(args, 30)?.check()
}

fn status_data(installed: bool, text: &str) -> Value {
    let mut status = "unknown";
    let mut pid = None;
    for line in text.lines() {
        if let Some(s) = line.strip_prefix("ActiveState=") {
            status = s;
        }
        if let Some(s) = line.strip_prefix("MainPID=") {
            pid = s.parse::<u32>().ok().filter(|x| *x != 0);
        }
    }
    let running = matches!(status, "active" | "activating" | "reloading");
    json!({"command":"status","installed":installed,"running":running,"pid":if running{pid}else{None},"status":status})
}

pub(super) fn status(_ctx: &Context) -> Result<Value> {
    let installed = owned_file(&unit_path()?, UNIT_HEADER)?.is_some();
    if super::in_service() {
        return Ok(
            json!({"command":"status","installed":installed,"running":true,"pid":std::process::id(),"status":"active"}),
        );
    }
    // Avoid querying a foreign system-wide unit with the same name when this
    // user has never registered Chimera (also common on a desktop without systemd).
    if !installed {
        return Ok(status_data(false, "ActiveState=inactive"));
    }
    let result =
        systemctl(&["show", "--property=ActiveState,MainPID", UNIT], 5).and_then(|output| {
            output.check()?;
            Ok(output.stdout)
        });
    Ok(match result {
        Ok(stdout) => status_data(installed, &stdout),
        Err(error) => {
            json!({"command":"status","installed":installed,"running":false,"pid":null,"status":"unknown","error":error.to_string()})
        }
    })
}

fn install(path: &Path, text: &str, mut call: impl FnMut(&[&str]) -> Result<()>) -> Result<()> {
    let previous = owned_file(path, UNIT_HEADER)?;
    atomic_write(path, text.as_bytes())?;
    if let Err(e) = call(&["daemon-reload"]).and_then(|_| call(&["enable", UNIT])) {
        match previous {
            Some(original) => atomic_write(path, original.as_bytes())?,
            None => fs::remove_file(path)?,
        }
        let _ = call(&["daemon-reload"]);
        return Err(e);
    }
    Ok(())
}

pub(super) fn service(ctx: &Context, action: &str, dry: bool) -> Result<Value> {
    let path = unit_path()?;
    if dry {
        let preview = if action == "install" {
            unit(&env::current_exe()?, &ctx.root)?
        } else {
            format!(
                "systemctl --user disable --now {UNIT}\nRemove {}\nsystemctl --user daemon-reload",
                path.display()
            )
        };
        return Ok(json!({"command":action,"dry_run":true,"preview":preview}));
    }
    match action {
        "install" => {
            install(&path, &unit(&env::current_exe()?, &ctx.root)?, manage)?;
            Ok(json!({"command":action,"installed":true}))
        }
        "uninstall" => {
            if owned_file(&path, UNIT_HEADER)?.is_some() {
                manage(&["disable", "--now", UNIT])?;
                fs::remove_file(path)?;
                manage(&["daemon-reload"])?;
            }
            Ok(json!({"command":action,"installed":false}))
        }
        "start" | "stop" => {
            ensure!(
                owned_file(&path, UNIT_HEADER)?.is_some(),
                "{}",
                ctx.tr("err.service.the_service_is_not_installed_run_service_install")
            );
            manage(&[action, UNIT])?;
            Ok(json!({"command":action,"running":action=="start"}))
        }
        _ => bail!("Unknown service operation"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn launcher_is_idempotent_and_leaves_existing_files_alone() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let exe = dir.path().join("app");
        fs::write(&exe, b"exe")?;
        let link = dir.path().join(".local/bin/chimera");
        assert!(link_action(&link, &exe, "add")?);
        assert!(link_action(&link, &exe, "show")?);
        assert!(!link_action(&link, &exe, "add")?);
        assert!(link_action(&link, &exe, "remove")?);
        fs::write(&link, b"foreign")?;
        assert!(!link_action(&link, &exe, "remove")?);
        assert!(link_action(&link, &exe, "add").is_err());
        assert_eq!(fs::read(&link)?, b"foreign");
        assert!(link_action(&link, &link, "show")?);
        assert!(!link_action(&link, &link, "add")?);
        assert!(!link_action(&link, &link, "remove")?);
        assert!(link.is_file());
        Ok(())
    }
    #[test]
    fn escaping_and_newline_rejection() -> Result<()> {
        let exe = Path::new("/x y/%U $USER");
        let entry = desktop_entry(exe, Path::new("/x"))?;
        assert!(entry.contains(r#"Exec="/x y/%%U \\$USER""#));
        assert!(entry.contains("\"--headless\""));
        assert!(unit(exe, Path::new("/x"))?.contains(r#"ExecStart="/x y/%%U $$USER""#));
        assert!(desktop_entry(exe, Path::new("/a\nInjected=true")).is_err());
        assert!(unit(Path::new("/\r"), exe).is_err());
        Ok(())
    }
    #[test]
    fn refresh_only_changes_enabled_owned_entries() -> Result<()> {
        let d = tempfile::tempdir()?;
        let file = d.path().join(ENTRY);
        let text = desktop_entry(Path::new("/app"), d.path())?;
        assert!(!update_entry(&file, &text, None)?);
        assert!(update_entry(&file, &text, Some(true))?);
        assert!(!update_entry(&file, &text, None)?);
        assert!(update_entry(&file, &text.replace("/app", "/new"), None)?);
        update_entry(&file, &text, Some(false))?;
        assert!(!file.exists());
        fs::write(&file, b"another file")?;
        assert!(update_entry(&file, &text, Some(false)).is_err());
        assert_eq!(fs::read(&file)?, b"another file");
        Ok(())
    }
    #[test]
    fn install_failure_restores_old_unit_and_reloads() -> Result<()> {
        let d = tempfile::tempdir()?;
        let path = d.path().join(UNIT);
        let old = unit(Path::new("/previous"), d.path())?;
        let new = unit(Path::new("/new"), d.path())?;
        for exists in [false, true] {
            if exists {
                fs::write(&path, &old)?;
            }
            let mut calls = vec![];
            let result = install(&path, &new, |args| {
                calls.push(args.join(" "));
                ensure!(args[0] != "enable", "not running");
                Ok(())
            });
            assert!(result.is_err());
            assert_eq!(
                calls,
                [
                    "daemon-reload",
                    "enable chimera-background.service",
                    "daemon-reload"
                ]
            );
            assert_eq!(path.exists(), exists);
            if exists {
                assert_eq!(fs::read_to_string(&path)?, old);
            }
        }
        Ok(())
    }
    #[test]
    fn status_ignores_stale_pid() {
        assert_eq!(
            status_data(true, "ActiveState=active\nMainPID=31")["pid"],
            31
        );
        assert_eq!(
            status_data(true, "MainPID=31\nActiveState=inactive")["pid"],
            Value::Null
        );
    }
}
