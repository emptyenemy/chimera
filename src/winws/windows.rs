//! Shared Windows driver services may belong to another application. Only
//! release a newly created service if no other winws engine is running.
use anyhow::{Result, ensure};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

const SERVICES: [&str; 2] = ["WinDivert", "WinDivert14"];

#[derive(Clone, Copy, PartialEq)]
enum Status {
    Missing,
    Stopped,
    Running,
    Unknown,
}

fn command(exe: &str, args: &[&str]) -> Result<(bool, String)> {
    let dir = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
        .join("System32");
    let mut cmd = Command::new(dir.join(exe));
    cmd.args(args)
        .creation_flags(0x0800_0000)
        .stdin(Stdio::null());
    let (status, text) = super::process::output(&mut cmd, Duration::from_secs(10), 20)?;
    Ok((status.success(), text))
}

fn service(name: &str) -> Status {
    use std::ptr::null;
    use windows_sys::Win32::{
        Foundation::{ERROR_SERVICE_DOES_NOT_EXIST, GetLastError},
        System::Services::{
            CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
            SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
            SERVICE_STOPPED,
        },
    };
    let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
    // SAFETY: null parameters select the local service database. The name
    // stays NUL-terminated throughout OpenServiceW, and each valid handle is
    // closed once. QueryServiceStatus initializes the supplied status buffer.
    unsafe {
        let manager = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return Status::Unknown;
        }
        let handle = OpenServiceW(manager, wide.as_ptr(), SERVICE_QUERY_STATUS);
        let status = if handle.is_null() {
            if GetLastError() == ERROR_SERVICE_DOES_NOT_EXIST {
                Status::Missing
            } else {
                Status::Unknown
            }
        } else {
            let mut state = SERVICE_STATUS::default();
            let ok = QueryServiceStatus(handle, &mut state);
            CloseServiceHandle(handle);
            match (ok != 0, state.dwCurrentState) {
                (true, SERVICE_RUNNING) => Status::Running,
                (true, SERVICE_STOPPED) => Status::Stopped,
                _ => Status::Unknown,
            }
        };
        CloseServiceHandle(manager);
        status
    }
}

pub(super) fn driver() -> Option<&'static str> {
    let states = SERVICES.map(service);
    if states.contains(&Status::Running) {
        Some("RUNNING")
    } else if states.contains(&Status::Stopped) {
        Some("STOPPED")
    } else {
        None
    }
}

pub(super) fn uses_timestamps(args: &[String]) -> bool {
    args.iter().any(|arg| {
        arg.contains(":tcp_ts")
            || arg
                .strip_prefix("--dpi-desync-fooling=")
                .is_some_and(|items| items.split(',').any(|s| s == "ts"))
    })
}

fn toggle(value: &str) -> Result<()> {
    let (ok, out) = command("netsh.exe", &["interface", "tcp", "set", "global", value])?;
    ensure!(ok, "{out}");
    Ok(())
}

pub(super) struct Settings {
    changed: bool,
    missing: Vec<&'static str>,
}

impl Settings {
    pub(super) fn prepare(required: bool) -> Self {
        let missing = SERVICES
            .into_iter()
            .filter(|s| service(s) == Status::Missing)
            .collect();
        let changed = required
            && command(
                "WindowsPowerShell\\v1.0\\powershell.exe",
                &[
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "(Get-NetTCPSetting -SettingName Internet -ErrorAction Stop).Timestamps",
                ],
            )
            .is_ok_and(|(ok, v)| ok && v.trim().eq_ignore_ascii_case("Disabled"))
            && toggle("timestamps=enabled").is_ok();
        Self { changed, missing }
    }
    pub(super) fn restore(&mut self, alone: bool) -> Result<()> {
        if self.changed {
            toggle("timestamps=disabled")?;
            self.changed = false;
        }
        for name in self.missing.drain(..) {
            if alone && service(name) == Status::Running {
                let (ok, text) = command("sc.exe", &["stop", name])?;
                ensure!(ok, "{text}");
            }
        }
        Ok(())
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        if self.changed {
            let _ = toggle("timestamps=disabled");
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn detect_only_real_timestamp_flags() {
        for (arg, yes) in [
            ("--dpi-desync-fooling=ts,badseq", true),
            ("--dpi-desync-fooling=tsx", false),
            ("--lua-desync=fake:tcp_ts", true),
            ("--comment=ts", false),
        ] {
            assert_eq!(super::uses_timestamps(&[arg.to_string()]), yes);
        }
    }
}
