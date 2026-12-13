//! User-scoped launchd jobs. Never replace another application's property list.
pub(super) use super::unix::{decode, path};
use super::{execute, path_str, unix::home};
use crate::{Context, atomic_write};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::{env, fs, path::PathBuf, process::Command};
const AUTO: &str = "io.github.emptyenemy.chimera.tray";
const SERVICE: &str = "io.github.emptyenemy.chimera.service";
const HEAD: &str =
    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- Chimera managed LaunchAgent -->\n";

fn file(label: &str) -> Result<PathBuf> {
    let dir = home()?.join("Library/LaunchAgents");
    ensure!(!dir.is_symlink(), "Unsafe LaunchAgents directory");
    Ok(dir.join(format!("{label}.plist")))
}
fn current(label: &str) -> Result<Option<String>> {
    let path = file(label)?;
    ensure!(!path.is_symlink(), "Unsafe LaunchAgent path");
    if !path.try_exists()? {
        return Ok(None);
    }
    let existing = fs::read_to_string(path)?;
    ensure!(
        existing.starts_with(HEAD) && existing.contains(&format!("<string>{label}</string>")),
        "LaunchAgent belongs to another installation"
    );
    Ok(Some(existing))
}
fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
fn definition(ctx: &Context, label: &str) -> Result<String> {
    let exe = env::current_exe()?;
    let mut args = vec![path_str(&exe)?, "--root", path_str(&ctx.root)?];
    if label == SERVICE {
        args.extend(["service", "run"])
    } else if cfg!(feature = "desktop") {
        args.push("--tray")
    } else {
        args.push("--headless")
    }
    let joined = args
        .iter()
        .map(|s| format!("<string>{}</string>", xml(s)))
        .collect::<String>();
    let data = xml(path_str(&ctx.data)?);
    Ok(format!(
        "{HEAD}<plist version=\"1.0\"><dict><key>Label</key><string>{label}</string><key>ProgramArguments</key><array>{joined}</array><key>EnvironmentVariables</key><dict><key>CHIMERA_DATA</key><string>{data}</string></dict><key>RunAtLoad</key><true/></dict></plist>\n"
    ))
}
fn install(ctx: &Context, label: &str) -> Result<bool> {
    let text = definition(ctx, label)?;
    if current(label)?.as_deref() == Some(&text) {
        return Ok(false);
    }
    atomic_write(&file(label)?, text.as_bytes())?;
    Ok(true)
}
fn remove(label: &str) -> Result<()> {
    if current(label)?.is_some() {
        fs::remove_file(file(label)?)?;
    }
    Ok(())
}
pub(super) fn refresh_autostart(ctx: &Context) -> Result<bool> {
    if current(AUTO)?.is_some() {
        install(ctx, AUTO)
    } else {
        Ok(false)
    }
}
pub(super) fn autostart(ctx: &Context, on: Option<bool>) -> Result<Value> {
    match on {
        Some(true) => {
            install(ctx, AUTO)?;
        }
        Some(false) => remove(AUTO)?,
        None => (),
    }
    Ok(json!({"enabled":current(AUTO)?.is_some()}))
}
fn domain() -> String {
    format!("gui/{}", unsafe { libc::getuid() })
}
fn inspect() -> Result<Option<String>> {
    let out = execute(
        Command::new("/bin/launchctl").args(["print", &format!("{}/{SERVICE}", domain())]),
        5,
    )?;
    Ok(out.success.then_some(out.stdout))
}
pub(super) fn status(_: &Context) -> Result<Value> {
    let installed = current(SERVICE)?.is_some();
    let raw = if installed {
        inspect()?.unwrap_or_default()
    } else {
        String::new()
    };
    let pid = raw
        .lines()
        .find_map(|s| s.trim().strip_prefix("pid = ")?.parse::<u32>().ok());
    let running = super::in_service() || pid.is_some();
    Ok(
        json!({"command":"status","installed":installed,"running":running,"pid":pid,"status":if running{"active"}else{"inactive"}}),
    )
}
pub(super) fn service(ctx: &Context, action: &str, dry: bool) -> Result<Value> {
    let path = file(SERVICE)?;
    if dry {
        let preview = if action == "install" {
            definition(ctx, SERVICE)?
        } else {
            format!(
                "launchctl bootout {}/{SERVICE}\n{}",
                domain(),
                path.display()
            )
        };
        return Ok(json!({"command":action,"preview":preview}));
    }
    let installed = current(SERVICE)?.is_some();
    let unit = format!("{}/{SERVICE}", domain());
    let ctl = |args: &[&str]| execute(Command::new("/bin/launchctl").args(args), 30)?.check();
    match action {
        "install" => {
            install(ctx, SERVICE)?;
        }
        "uninstall" | "stop" if installed => {
            if inspect()?.is_some() {
                ctl(&["bootout", &unit])?;
            }
            if action == "uninstall" {
                remove(SERVICE)?
            }
        }
        "start" if installed => {
            if inspect()?.is_some() {
                ctl(&["kickstart", &unit])?
            } else {
                ctl(&["bootstrap", &domain(), path_str(&path)?])?
            }
        }
        "stop" | "uninstall" => (),
        _ => bail!("Install the Chimera LaunchAgent first"),
    }
    Ok(json!({"command":action}))
}
