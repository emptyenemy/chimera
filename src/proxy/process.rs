use super::{Config, Runtime, routing, system};
use crate::{Context, components, write_json};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use sysinfo::{Process, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const EXE: &str = if cfg!(windows) {
    "sing-box.exe"
} else {
    "sing-box"
};

fn executable(ctx: &Context) -> PathBuf {
    ctx.root.join("bin").join("sing-box").join(EXE)
}
fn config_path(ctx: &Context) -> PathBuf {
    ctx.data.join("singbox-config.json")
}

pub(super) fn core(ctx: &Context) -> Value {
    let meta = components::installed(ctx, "singbox");
    let ver = meta
        .as_ref()
        .and_then(|v| v["version"].as_str())
        .map(|s| s.trim_start_matches('v'));
    json!({"present":executable(ctx).is_file(),"version":ver})
}

#[cfg(target_os = "linux")]
fn same_network(p: &Process) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(a) = std::fs::metadata("/proc/self/ns/net") else {
        return false;
    };
    let Ok(b) = std::fs::metadata(format!("/proc/{}/ns/net", p.pid())) else {
        return false;
    };
    a.ino() == b.ino() && a.dev() == b.dev()
}
#[cfg(not(target_os = "linux"))]
fn same_network(_p: &Process) -> bool {
    true
}

pub(super) fn apps() -> Value {
    let Ok(mut system) = System::new() else {
        return json!([]);
    };
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_exe(UpdateKind::Always)
            .with_user(UpdateKind::Always),
    );
    let me = sysinfo::get_current_pid()
        .ok()
        .and_then(|pid| system.process(pid));
    let mut entries = BTreeMap::<String, (String, usize)>::new();
    for p in system.processes().values() {
        #[cfg(windows)]
        if p.session_id().is_none_or(|id| {
            id.as_u32() == 0
                || me
                    .and_then(|m| m.session_id())
                    .is_some_and(|s| s.as_u32() != 0 && id != s)
        }) {
            continue;
        }
        #[cfg(not(windows))]
        if p.user_id().is_none() || p.user_id() != me.and_then(|m| m.user_id()) {
            continue;
        }
        let Some(name) = p.exe().and_then(Path::file_name).and_then(|s| s.to_str()) else {
            continue;
        };
        let key = name.to_lowercase();
        if cfg!(windows) && !key.ends_with(".exe") {
            continue;
        }
        entries.entry(key).or_insert((name.into(), 0)).1 += 1;
    }
    Value::Array(
        entries
            .into_values()
            .map(|(name, count)| json!({"name":name,"count":count}))
            .collect(),
    )
}

pub(super) fn current(runtime: &mut Runtime) -> bool {
    let Some(child) = runtime.child.as_mut() else {
        return false;
    };
    if let Ok(Some(exit)) = child.try_wait() {
        runtime.error = Some(format!("sing-box: {exit}"));
        runtime.child = None;
        return false;
    }
    true
}

// Match both executable and profile. A second installation, a different
// CHIMERA_DATA, and a process with unreadable image are never ours to stop.
fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}
fn matches_profile(ctx: &Context, exe: Option<&Path>, cmd: &[std::ffi::OsString]) -> bool {
    exe.is_some_and(|exe| same_path(exe, &executable(ctx)))
        && cmd.windows(3).any(|s| {
            s[0] == "run" && s[1] == "-c" && same_path(Path::new(&s[2]), &config_path(ctx))
        })
}
fn owned(ctx: &Context, p: &Process) -> bool {
    matches_profile(ctx, p.exe(), p.cmd())
}

fn instances() -> Result<System> {
    let mut system = System::new()?;
    // Unit tests never observe or signal real processes on the developer's desktop.
    if cfg!(test) {
        return Ok(system);
    }
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().without_tasks(),
    );
    let pids = system
        .processes()
        .iter()
        .filter(|(_, p)| p.name().eq_ignore_ascii_case(EXE))
        .map(|(id, _)| *id)
        .collect::<Vec<_>>();
    if pids.is_empty() {
        return Ok(system);
    }
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::nothing()
            .without_tasks()
            .with_exe(UpdateKind::Always)
            .with_cmd(UpdateKind::Always),
    );
    Ok(system)
}
fn candidates(system: &System) -> impl Iterator<Item = &Process> {
    system
        .processes()
        .values()
        .filter(|p| p.name().eq_ignore_ascii_case(EXE) && same_network(p))
}
pub(super) fn status(ctx: &Context, runtime: &mut Runtime) -> (bool, bool) {
    if current(runtime) {
        return (true, false);
    }
    let Ok(system) = instances() else {
        return (true, true);
    };
    let mut present = false;
    for p in candidates(&system) {
        if owned(ctx, p) {
            return (true, false);
        }
        present = true;
    }
    (present, present)
}

fn stop_child(child: &mut Child) -> Result<()> {
    if child.try_wait()?.is_some() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        // SAFETY: this is our unreaped child. Its PID cannot yet be reused.
        unsafe {
            libc::kill(child.id() as i32, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if child.try_wait()?.is_some() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    child.kill()?;
    child.wait()?;
    Ok(())
}

pub(super) fn stop(ctx: &Context, rt: &mut Runtime) -> Result<()> {
    let (running, external) = status(ctx, rt);
    // Always try to release a TUN even when desktop settings are unavailable.
    let pac = if rt.pac {
        system::disable(ctx)
    } else if !running || (!external && rt.child.is_none()) {
        system::cleanup_stale(ctx)
    } else {
        Ok(())
    };
    if pac.is_ok() {
        rt.pac = false;
    }
    if let Some(child) = rt.child.as_mut() {
        stop_child(child)?;
    }
    rt.child = None;
    if running && !external {
        let table = instances()?;
        for p in candidates(&table).filter(|p| owned(ctx, p)) {
            ensure!(
                p.kill_with(sysinfo::Signal::Term)
                    .unwrap_or_else(|| p.kill()),
                "Unable to stop previous sing-box process"
            );
            let mut probe = System::new()?;
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                probe.refresh_processes_specifics(
                    ProcessesToUpdate::Some(&[p.pid()]),
                    true,
                    ProcessRefreshKind::nothing(),
                );
                if probe
                    .process(p.pid())
                    .is_none_or(|q| q.start_time() != p.start_time())
                {
                    break;
                }
                ensure!(Instant::now() < deadline, "sing-box did not stop in time");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    pac
}

pub(super) fn start(ctx: &Context, rt: &mut Runtime, cfg: &Config) -> Result<()> {
    ensure!(
        cfg.pac() || crate::is_admin(),
        "{}",
        ctx.tr("err.admin.tun")
    );
    ensure!(
        !cfg.pac() || system::desktop_available(),
        "PAC requires a desktop session"
    );
    let built = routing::build(ctx, cfg)?;
    let (running, external) = status(ctx, rt);
    ensure!(!external, "{}", ctx.tr("err.backup.foreign_proxy"));
    if running {
        stop(ctx, rt)?;
    }
    components::ensure(ctx, "singbox")?;
    let exe = executable(ctx);
    ensure!(
        exe.is_file(),
        "{}",
        ctx.tr("err.proxy.manager.sing_box_is_not_installed_click_download_sing_bo")
    );
    routing::write_rules(ctx, cfg)?;
    let path = config_path(ctx);
    write_json(&path, &built)?;
    let log_dir = ctx.data.join("logs");
    std::fs::create_dir_all(&log_dir)?;
    let mut log_options = std::fs::OpenOptions::new();
    log_options.write(true).truncate(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        log_options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let log = log_options.open(log_dir.join("proxy.log"))?;
    let mut command = Command::new(&exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command
        .current_dir(exe.parent().unwrap())
        .arg("run")
        .arg("-c")
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    let ready = (|| -> Result<()> {
        std::thread::sleep(Duration::from_millis(1500));
        if let Some(status) = child.try_wait()? {
            bail!(
                "{}",
                ctx.tr("msg.modules.proxy.manager.sing_box_exited_code")
                    .replace("{p0}", &status.to_string())
                    .replace("{p1}", "logs/proxy.log")
            );
        }
        if cfg.pac() {
            system::enable(ctx)?;
        }
        Ok(())
    })();
    if let Err(e) = ready {
        rt.error = Some(e.to_string());
        stop_child(&mut child)?;
        return Err(e);
    }
    rt.child = Some(child);
    rt.pac = cfg.pac();
    rt.error = None;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_matching_image_and_profile_can_be_stopped() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = Context::new(temp.path().into());
        let exe = executable(&ctx);
        let mut cmd = vec![
            exe.clone().into_os_string(),
            "run".into(),
            "-c".into(),
            config_path(&ctx).into_os_string(),
        ];
        assert!(matches_profile(&ctx, Some(&exe), &cmd));
        assert!(!matches_profile(&ctx, None, &cmd));
        assert!(!matches_profile(
            &ctx,
            Some(&ctx.root.join("different").join(EXE)),
            &cmd
        ));
        cmd[3] = ctx.root.join("another-profile.json").into_os_string();
        assert!(!matches_profile(&ctx, Some(&exe), &cmd));
        assert!(!matches_profile(&ctx, Some(&exe), &[]));
    }
}
