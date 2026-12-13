//! Per-user launchers, cache cleanup and the background service.
//! Dispatch these locally. The resident host can belong to a different user.
use crate::Context;
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{Read, Seek},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

/// AppImage mount points disappear on exit. Persistent launchers must
/// reference the original executable, even when running from an extracted tree.
pub(crate) fn launcher() -> Result<std::path::PathBuf> {
    let exe = env::current_exe()?;
    #[cfg(target_os = "linux")]
    if let (Some(dir), Some(image)) = (env::var_os("APPDIR"), env::var_os("APPIMAGE")) {
        let path = Path::new(&image);
        if path.is_absolute() && path.is_file() && Path::new(&dir).join("usr/bin/chimera") == exe {
            return Ok(path.canonicalize()?);
        }
    }
    Ok(exe)
}

mod discord;
mod render;
pub use render::render;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(unix)]
mod unix;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
#[path = "system/macos.rs"]
mod platform;
#[cfg(any(windows, test))]
mod scheduler;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

static IN_SERVICE: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);

pub fn in_service() -> bool {
    IN_SERVICE.load(Ordering::Acquire)
}

pub fn service_stop_requested() -> bool {
    STOP.load(Ordering::Acquire)
}

pub fn service_status(ctx: &Context) -> Result<Value> {
    platform::status(ctx)
}

pub fn stop_if_running(ctx: &Context) -> Result<()> {
    if in_service() {
        STOP.store(true, Ordering::Release);
    } else if service_status(ctx)?["running"] == true {
        platform::service(ctx, "stop", false)?;
    }
    Ok(())
}

pub fn refresh_autostart(ctx: &Context) -> Result<bool> {
    if in_service() {
        return Ok(false);
    }
    platform::refresh_autostart(ctx)
}

fn serve(ctx: &Context) -> Result<Value> {
    ensure!(
        !IN_SERVICE.swap(true, Ordering::AcqRel),
        "Service is already running"
    );
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            STOP.store(false, Ordering::Release);
            IN_SERVICE.store(false, Ordering::Release);
        }
    }
    let _reset = Reset;
    #[cfg(windows)]
    let _service = platform::ServiceGuard::new(ctx)?;
    crate::host::serve(ctx)?;
    Ok(json!({"command":"run"}))
}

fn boolean(value: &str) -> Result<bool> {
    match value.trim().to_lowercase().as_str() {
        "on" | "true" | "1" | "yes" | "да" => Ok(true),
        "off" | "false" | "0" | "no" | "нет" => Ok(false),
        _ => bail!("Expected on/off"),
    }
}

pub fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["service", "run"] => serve(ctx),
        ["service", "status"] => service_status(ctx),
        ["service", "stop"] if in_service() => {
            stop_if_running(ctx)?;
            Ok(json!({"command":"stop","signaled":true}))
        }
        [
            "service",
            action @ ("install" | "uninstall" | "start" | "stop"),
        ] => platform::service(ctx, action, false),
        ["service", action @ ("install" | "uninstall"), "--dry-run"] => {
            platform::service(ctx, action, true)
        }
        ["autostart", "state"] => platform::autostart(ctx, None),
        ["autostart", "set", value] => platform::autostart(ctx, Some(boolean(value)?)),
        ["discord", "clear-cache"] => discord::clear(ctx),
        ["path", action @ ("show" | "add" | "remove")] => {
            let exe = launcher()?;
            let dir = exe.parent().context("Missing executable directory")?;
            let result = platform::path(&exe, action)?;
            let data = if *action == "show" {
                json!({"dir":dir,"in_path":result,"frozen":true})
            } else {
                json!({"dir":dir,"changed":result})
            };
            #[cfg(unix)]
            let data = unix::path_details(data)?;
            Ok(data)
        }
        _ => bail!("Invalid system command"),
    }
}

fn path_str(path: &Path) -> Result<&str> {
    let s = path.to_str().context("Invalid UTF-8 path")?;
    ensure!(
        path.is_absolute() && !s.chars().any(char::is_control),
        "Invalid launcher path"
    );
    Ok(s)
}

// Capture output without blocking on full pipes. Only the exact child we spawned
// is stopped on timeout. Never invoke a shell or interpolate user data as options.
struct Output {
    success: bool,
    stdout: String,
    stderr: String,
}

impl Output {
    fn check(&self) -> Result<()> {
        if self.success {
            return Ok(());
        }
        let message = if self.stderr.trim().is_empty() {
            self.stdout.trim()
        } else {
            self.stderr.trim()
        };
        bail!(
            "{}",
            if message.is_empty() {
                "System command failed"
            } else {
                message
            }
        )
    }
}

fn execute(cmd: &mut Command, seconds: u64) -> Result<Output> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    fn text(mut file: fs::File) -> Result<String> {
        file.rewind()?;
        let mut bytes = Vec::new();
        file.take(1024 * 1024).read_to_end(&mut bytes)?;
        Ok(platform::decode(&bytes))
    }
    let stdout = tempfile::tempfile()?;
    let stderr = tempfile::tempfile()?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Output {
                success: status.success(),
                stdout: text(stdout)?,
                stderr: text(stderr)?,
            });
        }
        if start.elapsed() >= Duration::from_secs(seconds) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("System command timed out after {seconds}s");
        }
        thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_extra_or_unsafe_arguments_before_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::new(dir.path().to_owned());
        for command in [
            "service start --dry-run",
            "service purge",
            "service run --install",
            "service install --now",
            "path add test",
            "discord clear-cache /",
            "autostart set maybe",
        ] {
            let args = command
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            assert!(run(&ctx, &args).is_err());
        }
    }
    #[test]
    fn toggles_are_compatible_with_cli() {
        assert!(boolean("ДА").unwrap());
        assert!(!boolean("0").unwrap());
        assert!(!boolean("Off").unwrap());
    }
}
