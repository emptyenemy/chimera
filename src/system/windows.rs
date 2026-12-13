use super::{Output, STOP, execute, path_str, scheduler};
use crate::{Context, atomic_write, is_admin};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
    sync::atomic::Ordering,
    thread,
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, WAIT_OBJECT_0},
        Globalization::{CP_OEMCP, MultiByteToWideChar},
        System::Threading::{
            CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, OpenEventW, OpenMutexW, SetEvent,
            WaitForSingleObject,
        },
        UI::WindowsAndMessaging::{
            HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
        },
    },
    core::w,
};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, KEY_SET_VALUE, REG_EXPAND_SZ},
    types::ToRegValue,
};

const SERVICE: &str = "CHIMERA-Service";
const AUTOSTART: &str = "CHIMERA";
const RUNNING: *const u16 = w!("Global\\CHIMERA_Service_Running");
const EVENT: *const u16 = w!("Global\\CHIMERA_Service_Stop");
const SYNCHRONIZE: u32 = 0x00100000;

pub(super) fn decode(raw: &[u8]) -> String {
    if raw.starts_with(&[0xff, 0xfe]) || raw.starts_with(&[0xfe, 0xff]) {
        let mut words = Vec::new();
        for &pair in raw[2..].as_chunks::<2>().0 {
            words.push(if raw[0] == 0xff {
                u16::from_le_bytes(pair)
            } else {
                u16::from_be_bytes(pair)
            });
        }
        return String::from_utf16_lossy(&words);
    }
    if let Ok(text) = std::str::from_utf8(raw) {
        return text.to_owned();
    }
    // schtasks may declare UTF-16 while actually writing the console code page.
    let mut buffer = vec![0; raw.len()];
    let count = unsafe {
        MultiByteToWideChar(
            CP_OEMCP,
            0,
            raw.as_ptr(),
            raw.len() as i32,
            buffer.as_mut_ptr(),
            buffer.len() as i32,
        )
    };
    if count == 0 {
        return String::from_utf8_lossy(raw).into_owned();
    }
    String::from_utf16_lossy(&buffer[..count as usize])
}

fn task(args: &[&str]) -> Result<Output> {
    let system = PathBuf::from(env::var_os("SystemRoot").context("SystemRoot is missing")?);
    execute(
        Command::new(system.join("System32/schtasks.exe")).args(args),
        if args.first() == Some(&"/Query") {
            5
        } else {
            30
        },
    )
}

fn query(name: &str) -> Result<Option<String>> {
    let output = task(&["/Query", "/TN", name, "/XML"])?;
    Ok(output.success.then_some(output.stdout))
}

fn create(name: &str, xml: &str) -> Result<()> {
    let mut file = tempfile::Builder::new().suffix(".xml").tempfile()?;
    let data: Vec<_> = std::iter::once(0xfeff)
        .chain(xml.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    file.write_all(&data)?;
    let path = file.into_temp_path();
    task(&["/Create", "/TN", name, "/XML", path_str(&path)?, "/F"])?.check()
}

fn remove(name: &str) -> Result<()> {
    if query(name)?.is_some() {
        task(&["/Delete", "/TN", name, "/F"])?.check()?;
    }
    Ok(())
}

fn target(ctx: &Context, service: bool) -> Result<(String, String)> {
    let exe = env::current_exe()?;
    let args = scheduler::arguments(path_str(&ctx.root)?, service, cfg!(feature = "desktop"))?;
    Ok((path_str(&exe)?.to_owned(), args))
}

fn xml(ctx: &Context, service: bool) -> Result<String> {
    let (exe, args) = target(ctx, service)?;
    let user = if service {
        None
    } else {
        let user = env::var("USERNAME")?;
        let domain = env::var("USERDOMAIN").unwrap_or_default();
        Some(if domain.is_empty() {
            user
        } else {
            format!("{domain}\\{user}")
        })
    };
    Ok(scheduler::task_xml(
        &exe,
        path_str(&ctx.root)?,
        &args,
        user.as_deref(),
    ))
}

pub(super) fn refresh_autostart(ctx: &Context) -> Result<bool> {
    if !is_admin() {
        return Ok(false);
    }
    let Some(current) = query(AUTOSTART)? else {
        return Ok(false);
    };
    let old = scheduler::registered_target(&current);
    if old == target(ctx, false)? || current.contains("<Enabled>false</Enabled>") {
        return Ok(false);
    }
    create(AUTOSTART, &xml(ctx, false)?)?;
    Ok(true)
}

pub(super) fn autostart(ctx: &Context, enabled: Option<bool>) -> Result<Value> {
    if let Some(value) = enabled {
        ensure!(is_admin(), "{}", ctx.tr("err.admin.autostart"));
        if value {
            create(AUTOSTART, &xml(ctx, false)?)?;
        } else {
            remove(AUTOSTART)?;
        }
    }
    let active = query(AUTOSTART)?.is_some_and(|xml| !xml.contains("<Enabled>false</Enabled>"));
    Ok(json!({"enabled":active,"supported":true}))
}

pub(super) fn path(exe: &Path, action: &str) -> Result<bool> {
    let directory = path_str(exe.parent().context("Missing executable directory")?)?;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let value: String = match hkcu
        .open_subkey("Environment")
        .and_then(|key| key.get_value("Path"))
    {
        Ok(value) => value,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let vars = regex::Regex::new(r"%([^%]+)%")?;
    let (inside, new) = scheduler::edit_path(&value, directory, action, |s| {
        vars.replace_all(s, |caps: &regex::Captures<'_>| {
            env::var(&caps[1]).unwrap_or_else(|_| caps[0].to_owned())
        })
        .into_owned()
    })?;
    if let Some(new) = new {
        let mut raw = new.to_reg_value();
        raw.vtype = REG_EXPAND_SZ;
        let (key, _) = hkcu.create_subkey_with_flags("Environment", KEY_SET_VALUE)?;
        key.set_raw_value("Path", &raw)?;
        // The UTF-16 string is a static literal and remains valid until broadcast returns.
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0,
                w!("Environment") as isize,
                SMTO_ABORTIFHUNG,
                3000,
                null_mut(),
            );
        }
        return Ok(true);
    }
    Ok(action == "show" && inside)
}

fn owned(handle: std::os::windows::io::RawHandle) -> io::Result<OwnedHandle> {
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // Called exactly once for each successful Create/Open call below.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn running() -> Result<bool> {
    match owned(unsafe { OpenMutexW(SYNCHRONIZE, 0, RUNNING) }) {
        Ok(_) => Ok(true),
        Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn signal() -> Result<bool> {
    if !running()? {
        return Ok(false);
    }
    let event = owned(unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, EVENT) })?;
    if unsafe { SetEvent(event.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(true)
}

/// Lifecycle of the Task Scheduler service. The pid file is informational;
/// a global mutex, held by this process, determines whether it is running.
pub(super) struct ServiceGuard {
    _mutex: OwnedHandle,
    waiter: Option<thread::JoinHandle<()>>,
    pid: PathBuf,
}

impl ServiceGuard {
    pub(super) fn new(ctx: &Context) -> Result<Self> {
        let raw = unsafe { CreateMutexW(null(), 0, RUNNING) };
        let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        let mutex = owned(raw)?;
        ensure!(!exists, "Service already running");
        let event = owned(unsafe { CreateEventW(null(), 1, 0, EVENT) })?;
        let pid = ctx.data.join("service.pid");
        atomic_write(&pid, std::process::id().to_string().as_bytes())?;
        let mut guard = Self {
            _mutex: mutex,
            waiter: None,
            pid,
        };
        guard.waiter = Some(thread::Builder::new().name("service-stop".into()).spawn(
            move || {
                while !STOP.load(Ordering::Acquire) {
                    if unsafe { WaitForSingleObject(event.as_raw_handle(), 250) } == WAIT_OBJECT_0 {
                        STOP.store(true, Ordering::Release);
                    }
                }
            },
        )?);
        Ok(guard)
    }
}
impl Drop for ServiceGuard {
    fn drop(&mut self) {
        STOP.store(true, Ordering::Release);
        if let Some(waiter) = self.waiter.take() {
            let _ = waiter.join();
        }
        let _ = fs::remove_file(&self.pid);
    }
}

pub(super) fn status(ctx: &Context) -> Result<Value> {
    let live = running()?;
    let pid = if live {
        fs::read_to_string(ctx.data.join("service.pid"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
    } else {
        None
    };
    Ok(
        json!({"command":"status","installed":query(SERVICE)?.is_some(),"running":live,"pid":pid,"status":if live{"active"}else{"inactive"}}),
    )
}

pub(super) fn service(ctx: &Context, action: &str, dry: bool) -> Result<Value> {
    if dry {
        let preview = if action == "install" {
            xml(ctx, true)?
        } else {
            format!("schtasks /Delete /TN {SERVICE} /F")
        };
        return Ok(json!({"command":action,"dry_run":true,"preview":preview}));
    }
    match action {
        "install" => {
            create(SERVICE, &xml(ctx, true)?)?;
            Ok(json!({"command":action,"installed":true}))
        }
        "uninstall" => {
            remove(SERVICE)?;
            Ok(json!({"command":action,"installed":false}))
        }
        "start" => {
            ensure!(
                query(SERVICE)?.is_some(),
                "{}",
                ctx.tr("err.service.the_service_is_not_installed_run_service_install")
            );
            task(&["/Run", "/TN", SERVICE])?.check()?;
            Ok(json!({"command":action,"started":true}))
        }
        "stop" => Ok(json!({"command":action,"signaled":signal()?})),
        _ => bail!("Unknown service operation"),
    }
}
