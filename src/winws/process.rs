//! Own the child handle for its entire life. Process names are only used to
//! identify conflicts; neither stop nor cleanup can kill another application's
//! engine, even if it runs the same executable.
#[cfg(target_os = "linux")]
use super::linux;
#[cfg(windows)]
use super::windows;
use super::{Context, Shape, component, finalize, guard_paths, hostlists, strategy};
use crate::components;
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

fn executable(engine: &str) -> &'static str {
    if cfg!(target_os = "macos") {
        return "utunws";
    }
    match (cfg!(windows), engine == "zapret2") {
        (true, true) => "winws2.exe",
        (true, false) => "winws.exe",
        (false, true) => "nfqws2",
        (false, false) => "nfqws",
    }
}

fn external_process() -> bool {
    let Ok(mut system) = System::new() else {
        return true;
    };
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().without_tasks(),
    );
    system.processes().values().any(|p| {
        ["zapret2", "zapret1"]
            .iter()
            .any(|engine| p.name().eq_ignore_ascii_case(executable(engine)))
    })
}

fn diagnostic(mut file: File, tail: usize) -> Result<String> {
    // Limit memory even if an engine wrote an extremely large usage dump.
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(256 * 1024)))?;
    let mut buf = vec![];
    file.take(256 * 1024).read_to_end(&mut buf)?;
    let raw = String::from_utf8_lossy(&buf);
    let lines = raw.lines().map(str::trim).filter(|s| !s.is_empty());
    let mut details = lines
        .clone()
        .filter(|s| {
            matches!(
                s.split_once(':')
                    .map(|(name, _)| name.to_ascii_lowercase())
                    .as_deref(),
                Some("winws2" | "winws" | "nfqws" | "nfqws2")
            )
        })
        .take(8)
        .collect::<Vec<_>>();
    if details.is_empty() {
        details = lines.rev().take(tail).collect();
        details.reverse();
    }
    Ok(details.join(" | ").chars().take(4096).collect())
}

fn wait(child: &mut Child, timeout: Duration) -> Result<Option<ExitStatus>> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if start.elapsed() >= timeout {
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(40));
    }
}

pub(super) fn output(
    command: &mut Command,
    timeout: Duration,
    tail: usize,
) -> Result<(ExitStatus, String)> {
    let log = tempfile::tempfile()?;
    let mut child = command
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .spawn()?;
    let status = match wait(&mut child, timeout) {
        Ok(Some(s)) => s,
        other => {
            let _ = child.kill();
            let _ = child.wait();
            other?;
            bail!("Timed out after {} s", timeout.as_secs());
        }
    };
    Ok((status, diagnostic(log, tail)?))
}

struct Plan {
    _preview: Option<tempfile::TempDir>,
    command: Command,
    shape: Shape,
    #[cfg(target_os = "linux")]
    inputs: Option<linux::Inputs>,
    #[cfg(target_os = "linux")]
    rules: String,
    #[cfg(target_os = "macos")]
    rules: String,
    #[cfg(windows)]
    timestamps: bool,
}

fn prepare(ctx: &Context, lines: Vec<String>, engine: &str, dry: bool) -> Result<Plan> {
    let name = component(engine)?;
    let root = std::path::absolute(components::path(ctx, name)?)?;
    guard_paths(ctx)?;
    let preview = if dry {
        ensure!(
            components::installed(ctx, name).is_some(),
            "Install the local engine first: chimera components install {name}"
        );
        let tmp = tempfile::tempdir()?;
        if hostlists(ctx).is_dir() {
            for item in fs::read_dir(hostlists(ctx))? {
                let item = item?;
                if item.file_type()?.is_file()
                    && item.path().extension().is_some_and(|e| e == "txt")
                {
                    let path = tmp.path().join(item.file_name());
                    fs::copy(item.path(), path)?;
                }
            }
        }
        Some(tmp)
    } else {
        None
    };
    let folder = preview
        .as_ref()
        .map(|t| t.path().to_path_buf())
        .unwrap_or_else(|| hostlists(ctx));
    let (args, shape) = finalize(ctx, lines, &root, &folder)?;
    #[cfg(target_os = "linux")]
    let (mut args, rules) = linux::prepare(args)?;
    #[cfg(target_os = "macos")]
    let (args, rules) = super::macos::split(args)?;
    if !dry {
        components::ensure(ctx, name)?;
    }
    let exe = root.join(executable(engine));
    ensure!(
        exe.is_file() && !exe.is_symlink() && !root.is_symlink(),
        ctx.tr("err.winws.manager.winws2_exe_was_not_found_check_bin_zapret_win_bu")
    );
    #[cfg(target_os = "linux")]
    let inputs = if crate::is_admin() {
        Some(linux::Inputs::create(&folder, &mut args, &root)?)
    } else {
        None
    };
    let mut command = Command::new(exe);
    command.current_dir(&root).stdin(Stdio::null());
    if dry {
        command.arg("--dry-run");
        #[cfg(windows)]
        command.env("__COMPAT_LAYER", "RunAsInvoker");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command.args(&args);
    Ok(Plan {
        _preview: preview,
        command,
        shape,
        #[cfg(target_os = "linux")]
        inputs,
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        rules,
        #[cfg(windows)]
        timestamps: windows::uses_timestamps(&args),
    })
}

pub(super) fn dry_run(
    ctx: &Context,
    lines: Vec<String>,
    engine: &str,
    translated: bool,
) -> Result<Value> {
    let mut plan = prepare(ctx, lines, engine, true)?;
    let (status, message) = output(&mut plan.command, Duration::from_secs(30), 3)?;
    Ok(json!({"ok":status.success(),"engine":engine,"message":message,"translated":translated}))
}

struct Running {
    child: Child,
    data: PathBuf,
    id: String,
    engine: String,
    shape: Shape,
    #[cfg(target_os = "linux")]
    capture: bool,
    #[cfg(target_os = "macos")]
    capture: super::macos::Capture,
    #[cfg(target_os = "linux")]
    inputs: Option<linux::Inputs>,
    #[cfg(windows)]
    settings: windows::Settings,
}

impl Running {
    fn stop(&mut self) -> Result<()> {
        #[cfg(target_os = "linux")]
        let cleanup = if self.capture {
            let removed = linux::deactivate();
            if removed.is_ok() {
                self.capture = false;
            }
            removed
        } else {
            Ok(())
        };
        #[cfg(target_os = "macos")]
        let cleanup = self.capture.clear();
        if self.child.try_wait()?.is_none() {
            #[cfg(unix)]
            {
                // SAFETY: this is our unreaped child; a zombie's PID cannot
                // be recycled until we call wait.
                unsafe {
                    libc::kill(self.child.id() as i32, libc::SIGTERM);
                }
                wait(&mut self.child, Duration::from_secs(3))?;
            }
            if self.child.try_wait()?.is_none() {
                self.child.kill()?;
                self.child.wait()?;
            }
        }
        #[cfg(unix)]
        cleanup?;
        #[cfg(windows)]
        self.settings.restore(!external_process())?;
        Ok(())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[derive(Default)]
pub(super) struct Runtime {
    active: Option<Running>,
    error: Option<(PathBuf, String)>,
    generation: u64,
}

fn log_path(ctx: &Context) -> PathBuf {
    ctx.data.join("logs/winws.log")
}

fn exited(ctx: &Context, status: ExitStatus) -> String {
    let details = File::open(log_path(ctx))
        .ok()
        .and_then(|f| diagnostic(f, 4).ok())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ctx.tr("msg.modules.winws.manager.no_output"));
    ctx.tr("msg.modules.winws.manager.winws2_exited_code")
        .replace(
            "{p0}",
            &status
                .code()
                .map(|n| n.to_string())
                .unwrap_or_else(|| status.to_string()),
        )
        .replace("{p1}", &details)
}

impl Runtime {
    pub(super) const fn new() -> Self {
        Self {
            active: None,
            error: None,
            generation: 0,
        }
    }
    fn owned(&self, ctx: &Context) -> Option<&Running> {
        self.active.as_ref().filter(|r| r.data == ctx.data)
    }
    pub(super) fn current(&self, ctx: &Context) -> Option<&str> {
        self.owned(ctx).map(|p| p.id.as_str())
    }
    pub(super) fn engine(&self, ctx: &Context) -> Option<String> {
        self.owned(ctx).map(|p| p.engine.clone())
    }
    pub(super) fn shape(&self, ctx: &Context) -> Option<Shape> {
        self.owned(ctx).map(|p| p.shape)
    }
    pub(super) fn external(&self, ctx: &Context) -> bool {
        self.owned(ctx).is_none() && (self.active.is_some() || external_process())
    }
    pub(super) fn error(&self, ctx: &Context) -> Option<&str> {
        self.error
            .as_ref()
            .filter(|(p, _)| p == &ctx.data)
            .map(|(_, s)| s.as_str())
    }
    pub(super) fn poll(&mut self, ctx: &Context) -> Result<()> {
        let Some(p) = self.active.as_mut().filter(|p| p.data == ctx.data) else {
            return Ok(());
        };
        if let Some(status) = p.child.try_wait()? {
            self.error = Some((ctx.data.clone(), exited(ctx, status)));
            self.stop(ctx)?;
        } else {
            #[cfg(target_os = "macos")]
            if !p.capture.unchanged() {
                self.error = Some((
                    ctx.data.clone(),
                    "Network changed. Restart the strategy.".into(),
                ));
                return self.stop(ctx);
            }
            #[cfg(target_os = "linux")]
            if let Some(inputs) = p.inputs.as_mut() {
                self.error = inputs
                    .sync()
                    .err()
                    .map(|e| (ctx.data.clone(), e.to_string()));
            }
        }
        Ok(())
    }

    pub(super) fn stop(&mut self, ctx: &Context) -> Result<()> {
        if let Some(r) = self.active.as_mut().filter(|r| r.data == ctx.data) {
            r.stop()?;
            self.active = None;
        }
        Ok(())
    }

    pub(super) fn start(&mut self, ctx: &Context, id: &str, engine: &str) -> Result<()> {
        ensure!(crate::is_admin(), ctx.tr("err.admin.winws"));
        ensure!(!self.external(ctx), ctx.tr("err.winws.foreign"));
        let lines = strategy::lines(ctx, id, engine)?;
        let mut plan = prepare(ctx, lines, engine, false)?;
        let path = log_path(ctx);
        ensure!(
            !path.is_symlink() && !ctx.data.join("logs").is_symlink(),
            "Invalid log path"
        );
        fs::create_dir_all(ctx.data.join("logs"))?;
        self.stop(ctx)?;
        let log = File::create(path)?;
        #[cfg(windows)]
        let settings = windows::Settings::prepare(plan.timestamps);
        #[cfg(target_os = "macos")]
        let capture = super::macos::Capture::prepare(&mut plan.command, &plan.rules)?;
        let child = plan
            .command
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()
            .map_err(|e| {
                anyhow::anyhow!(
                    ctx.tr("err.winws.manager.could_not_start_winws2")
                        .replace("{p0}", &e.to_string())
                )
            })?;
        let mut active = Running {
            child,
            data: ctx.data.clone(),
            id: id.into(),
            engine: engine.into(),
            shape: plan.shape,
            #[cfg(target_os = "linux")]
            capture: false,
            #[cfg(target_os = "macos")]
            capture,
            #[cfg(target_os = "linux")]
            inputs: plan.inputs,
            #[cfg(windows)]
            settings,
        };
        if let Some(status) = wait(&mut active.child, Duration::from_secs(1))? {
            let message = exited(ctx, status);
            self.error = Some((ctx.data.clone(), message.clone()));
            bail!(message);
        }
        #[cfg(target_os = "linux")]
        {
            linux::activate(&plan.rules)?;
            active.capture = true;
        }
        #[cfg(target_os = "macos")]
        active.capture.activate(&mut active.child)?;
        let generation = self.generation.wrapping_add(1);
        let owner = ctx.clone();
        thread::Builder::new()
            .name("chimera-winws".into())
            .spawn(move || {
                loop {
                    thread::sleep(Duration::from_secs(1));
                    let mut runtime = super::RUNTIME.lock();
                    if runtime.generation != generation || runtime.active.is_none() {
                        break;
                    }
                    if let Err(e) = runtime.poll(&owner) {
                        runtime.error = Some((owner.data.clone(), e.to_string()));
                    }
                }
            })?;
        self.generation = generation;
        self.error = None;
        self.active = Some(active);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn diagnostic_prefers_reason_over_usage() -> Result<()> {
        let mut log = tempfile::tempfile()?;
        writeln!(log, "nfqws2: invalid arguments\nUsage: ...\n...\n...\n...")?;
        assert_eq!(diagnostic(log, 3)?, "nfqws2: invalid arguments");
        let mut log = tempfile::tempfile()?;
        writeln!(log, "line 1\n\nline 2\nline 3")?;
        assert_eq!(diagnostic(log, 2)?, "line 2 | line 3");
        Ok(())
    }
}
