//! Shared lifetime for the service, tray, desktop and background process.
use crate::{
    Context, diagnostics, dns, fix, hosts, ipc, lists, proxy, system, tg, trial, update, winws,
};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::thread;
use std::time::{Duration, Instant};

static CLOSE: AtomicBool = AtomicBool::new(false);
static SHOW: AtomicBool = AtomicBool::new(false);
pub(crate) static WINDOW_DRAWN: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicBool = AtomicBool::new(false);
static RESTART: AtomicBool = AtomicBool::new(false);
static REMOTE: AtomicBool = AtomicBool::new(false);
static STARTING: AtomicBool = AtomicBool::new(false);
pub(crate) fn starting() -> bool {
    STARTING.load(SeqCst)
}
static READY: AtomicBool = AtomicBool::new(false);

pub(crate) fn remote_desktop() -> bool {
    REMOTE.load(SeqCst)
}
pub fn closing() -> bool {
    CLOSE.load(SeqCst) || system::service_stop_requested() || update::quit_requested()
}
pub fn take_show() -> bool {
    SHOW.swap(false, SeqCst)
}
pub fn request(action: &str) -> Result<Value> {
    match action {
        "@hello" => {
            return Ok(
                json!({"pid":std::process::id(),"protocol":crate::PROTOCOL,"version":crate::VERSION,"window":WINDOW.load(SeqCst),"ready":READY.load(SeqCst)}),
            );
        }
        "@show" => {
            SHOW.store(true, SeqCst);
            return Ok(json!({"window":WINDOW.load(SeqCst)}));
        }
        "@restart" => {
            ensure!(
                !system::in_service(),
                "Restart the system service through its service manager"
            );
            RESTART.store(true, SeqCst);
            CLOSE.store(true, SeqCst);
        }
        "@stop" => CLOSE.store(true, SeqCst),
        _ => bail!("Unknown control action"),
    };
    Ok(json!({"action":action.trim_start_matches('@')}))
}

fn spawn(ctx: &Context, mode: &str) -> Result<std::process::Child> {
    let mut cmd = Command::new(crate::system::launcher()?);
    cmd.arg(mode)
        .arg("--root")
        .arg(&ctx.root)
        .env("CHIMERA_DATA", &ctx.data)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    Ok(cmd.spawn()?)
}

pub fn control(ctx: &Context, command: &str) -> Result<Value> {
    let hello = || ipc::request(ctx, &["@hello".into()]);
    let previous = hello()?;
    let old_pid = previous.as_ref().and_then(|v| v["pid"].as_u64());
    let mut child = None;
    match command {
        "start" if previous.is_some() => {
            if previous.as_ref().is_some_and(|s| s["ready"] == true) {
                return Ok(json!({"running":true,"started":false}));
            }
        }
        "start" => child = Some(spawn(ctx, "--headless")?),
        "stop" if previous.is_none() => return Ok(json!({"running":false})),
        "stop" | "restart" => {
            ensure!(previous.is_some(), ctx.tr("cli.err.not_running"));
            ipc::request(ctx, &[format!("@{command}")])?;
        }
        _ => bail!("Unsupported command"),
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        thread::sleep(Duration::from_millis(80));
        if let Some(proc) = child.as_mut()
            && proc.try_wait()?.is_some()
        {
            bail!(ctx.tr("cli.err.start_wait"))
        }
        if let Ok(status) = hello() {
            match status {
                None if command == "stop" => return Ok(json!({"running":false})),
                Some(status)
                    if command != "stop"
                        && (command == "start" || status["pid"].as_u64() != old_pid)
                        && status["ready"] == true =>
                {
                    return Ok(
                        json!({"running":true,"started":child.is_some() || command=="restart"}),
                    );
                }
                _ => (),
            }
        }
    }
    bail!(ctx.tr(if command == "stop" {
        "cli.err.stop_timeout"
    } else {
        "cli.err.start_wait"
    }))
}

fn report(ctx: &Context, task: &str, result: Result<()>) {
    if let Err(e) = result {
        let line = format!(
            "{} {task}: {}",
            jiff::ZonedDateTime::now().strftime("%F %T"),
            diagnostics::mask(&e.to_string())
        );
        let dir = ctx.data.join("logs");
        let path = dir.join("chimera.log");
        let _ = std::fs::create_dir_all(&dir);
        if path.is_symlink() {
            return;
        }
        if path.metadata().is_ok_and(|m| m.len() > 1 << 20) {
            let _ = std::fs::rename(&path, dir.join("chimera.log.1"));
        }
        if let Ok(mut log) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(log, "{line}");
        }
    }
}

fn periodic(
    ctx: &Context,
    name: &'static str,
    seconds: u64,
    mut poll: impl FnMut(&Context) -> Result<()> + Send + 'static,
) -> thread::JoinHandle<()> {
    let ctx = ctx.clone();
    thread::spawn(move || {
        while !closing() {
            thread::park_timeout(Duration::from_secs(seconds));
            if !closing() {
                report(&ctx, name, poll(&ctx));
            }
        }
    })
}

pub fn serve(ctx: &Context) -> Result<()> {
    owner(ctx, "--headless")
}

pub fn launch(ctx: &Context, mode: &str) -> Result<()> {
    if mode != "--headless" {
        // A double-click allocates a private console for our dual-purpose
        // executable. Keep an inherited terminal intact for command-line users.
        #[cfg(all(windows, feature = "desktop"))]
        {
            use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
            let mut ids = [0u32; 2];
            // SAFETY: the OS writes at most two process ids into this array.
            unsafe {
                if GetConsoleProcessList(ids.as_mut_ptr(), 2) == 1 && ids[0] == std::process::id() {
                    FreeConsole();
                }
            }
        }
        #[cfg(not(feature = "desktop"))]
        bail!("This build has no desktop interface");
        #[cfg(feature = "desktop")]
        if let Some(info) = ipc::request(ctx, &["@show".into()])? {
            if info["window"] == true {
                return Ok(());
            }
            REMOTE.store(true, SeqCst);
            let result = crate::desktop::launch(ctx.clone());
            REMOTE.store(false, SeqCst);
            return result;
        }
    }
    owner(ctx, mode)
}

fn owner(ctx: &Context, mode: &str) -> Result<()> {
    let interactive = mode != "--headless";
    let _ = ctrlc::set_handler(|| CLOSE.store(true, SeqCst));
    STARTING.store(true, SeqCst);
    let mut server = ipc::Server::start(ctx)?;
    WINDOW.store(interactive, SeqCst);
    let mut watcher = lists::Watcher::new(ctx)?;
    let mut background = hosts::Background::default();
    let mut auto = fix::Watch::default();
    let trial_recovery = trial::recover(ctx);
    let fix_recovery = fix::recover(ctx);
    let restored = trial_recovery.is_ok() && fix_recovery.is_ok();
    report(ctx, "trial", trial_recovery);
    report(ctx, "fix", fix_recovery);
    if restored && !trial::busy(ctx) && !fix::blocks_changes(ctx) {
        report(ctx, "winws", winws::autostart(ctx));
        report(ctx, "proxy", proxy::autostart(ctx));
        report(ctx, "tg", tg::autostart(ctx));
    }
    if !system::in_service() {
        update::background(ctx);
        if interactive {
            report(ctx, "autostart", system::refresh_autostart(ctx).map(drop));
        }
    }
    let workers = [
        periodic(ctx, "dns", 1, dns::poll),
        periodic(ctx, "proxy-watch", 3, proxy::poll),
        periodic(ctx, "components", 3600, |ctx| {
            if !system::in_service() && crate::config::load(ctx)?["update_check"] == true {
                crate::components::maintain(ctx)?;
            }
            Ok(())
        }),
        periodic(ctx, "lists", 1, move |ctx| {
            if let Some(_guard) = crate::mutation_lock().try_lock()
                && !trial::busy(ctx)
                && !fix::blocks_changes(ctx)
            {
                watcher.poll(ctx)?;
            }
            Ok(())
        }),
        periodic(ctx, "hosts", 30, move |ctx| background.poll(ctx)),
        periodic(ctx, "proxy", 300, |ctx| {
            if trial::busy(ctx) || fix::blocks_changes(ctx) {
                Ok(())
            } else {
                proxy::failover_tick(ctx)
            }
        }),
        periodic(ctx, "fix", 30, move |ctx| auto.poll(ctx)),
    ];
    READY.store(true, SeqCst);
    STARTING.store(false, SeqCst);
    let run = || -> Result<()> {
        #[cfg(feature = "desktop")]
        if interactive {
            return crate::desktop::launch(ctx.clone());
        }
        while !closing() {
            thread::sleep(Duration::from_millis(150));
        }
        Ok(())
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
    CLOSE.store(true, SeqCst);
    READY.store(false, SeqCst);
    for t in &workers {
        t.thread().unpark()
    }
    if fix::active(ctx) {
        let _ = fix::run(ctx, &["fix".into(), "cancel".into()]);
    }
    server.drain();
    for t in workers {
        let _ = t.join();
    }
    // Hold the single-instance lock through all rollbacks.
    let mut errors = Vec::new();
    for (name, done) in [
        ("dns", dns::shutdown(ctx)),
        ("trial", trial::recover(ctx)),
        ("fix", fix::recover(ctx)),
        ("tg", tg::shutdown(ctx)),
        ("proxy", proxy::shutdown(ctx)),
        ("winws", winws::shutdown(ctx)),
    ] {
        if done.is_err() {
            errors.push(name);
        }
        report(ctx, name, done);
    }
    drop(server);
    let result = result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    result?;
    ensure!(errors.is_empty(), "Shutdown error: {}", errors.join(", "));
    if RESTART.load(SeqCst) {
        spawn(ctx, mode)?;
    }
    Ok(())
}
