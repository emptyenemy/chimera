//! Only a PAC URL pointing to this profile's file belongs to this instance.
//! Never undo settings another client established after we started.
use crate::Context;
use anyhow::{Result, anyhow, ensure};
use url::Url;

pub fn pac_url(ctx: &Context) -> Result<String> {
    let path = std::path::absolute(ctx.data.join("proxy.pac"))?;
    Url::from_file_path(path)
        .map(String::from)
        .map_err(|_| anyhow!("Invalid PAC path"))
}

pub(super) fn desktop_available() -> bool {
    !(cfg!(windows) && crate::system::in_service())
}

pub fn system_proxy_mode() -> Option<String> {
    if !desktop_available() {
        return None;
    }
    platform::Desktop.read().ok().map(|settings| settings.mode)
}

pub fn system_pac_url() -> Option<String> {
    if !desktop_available() {
        return None;
    }
    let state = platform::Desktop.read().ok()?;
    (state.mode == "auto" && !state.url.is_empty()).then_some(state.url)
}

struct Settings {
    mode: String,
    url: String,
}

trait DesktopSettings {
    fn read(&self) -> Result<Settings>;
    fn set(&self, url: &str) -> Result<()>;
    fn clear(&self) -> Result<()>;
}

fn apply(desktop: &impl DesktopSettings, url: &str, on: bool) -> Result<()> {
    let current = desktop.read()?;
    if !on {
        if current.mode == "auto" && current.url == url {
            desktop.clear()?;
        }
        return Ok(());
    }
    if current.mode == "auto" && current.url == url {
        return Ok(());
    }
    ensure!(
        current.mode == "none" && (current.url.is_empty() || current.url == url),
        "A different system proxy is configured. Disable it before enabling Chimera PAC."
    );
    if let Err(e) = desktop.set(url).and_then(|_| {
        let after = desktop.read()?;
        ensure!(
            after.mode == "auto" && after.url == url,
            "Desktop did not accept the PAC settings"
        );
        Ok(())
    }) {
        if desktop
            .read()
            .is_ok_and(|s| s.url == url && matches!(s.mode.as_str(), "none" | "auto"))
        {
            desktop.clear()?;
        }
        return Err(e);
    }
    Ok(())
}

pub(super) fn enable(ctx: &Context) -> Result<()> {
    apply(&platform::Desktop, &pac_url(ctx)?, true)?;
    refresh();
    Ok(())
}

pub(super) fn cleanup_stale(ctx: &Context) -> Result<()> {
    if ctx.data.join("proxy.pac").is_file() && system_pac_url().as_deref() == Some(&pac_url(ctx)?) {
        disable(ctx)?;
    }
    Ok(())
}

pub(super) fn disable(ctx: &Context) -> Result<()> {
    if !desktop_available() {
        return Ok(());
    }
    apply(&platform::Desktop, &pac_url(ctx)?, false)?;
    refresh();
    Ok(())
}

pub(super) use platform::refresh;

#[cfg(windows)]
mod platform {
    use super::*;
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE},
    };

    pub(super) struct Desktop;
    fn key(access: u32) -> std::io::Result<RegKey> {
        RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(
            r"Software\Microsoft\Windows\CurrentVersion\Internet Settings",
            access,
        )
    }
    impl DesktopSettings for Desktop {
        fn read(&self) -> Result<Settings> {
            let k = key(KEY_READ)?;
            let url: String = match k.get_value("AutoConfigURL") {
                Ok(v) => v,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(e) => return Err(e.into()),
            };
            let mode = if !url.is_empty() {
                "auto"
            } else if k.get_value::<u32, _>("ProxyEnable").unwrap_or(0) != 0 {
                "manual"
            } else {
                "none"
            };
            Ok(Settings {
                mode: mode.into(),
                url,
            })
        }
        fn set(&self, url: &str) -> Result<()> {
            key(KEY_SET_VALUE)?.set_value("AutoConfigURL", &url)?;
            Ok(())
        }
        fn clear(&self) -> Result<()> {
            key(KEY_SET_VALUE)?.delete_value("AutoConfigURL")?;
            Ok(())
        }
    }

    pub(in crate::proxy) fn refresh() {
        #[link(name = "wininet")]
        unsafe extern "system" {
            fn InternetSetOptionW(
                handle: *mut std::ffi::c_void,
                option: u32,
                buffer: *mut std::ffi::c_void,
                length: u32,
            ) -> i32;
        }
        // SAFETY: SETTINGS_CHANGED and REFRESH accept a null session and no buffer.
        unsafe {
            for option in [39, 37] {
                InternetSetOptionW(std::ptr::null_mut(), option, std::ptr::null_mut(), 0);
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod platform;
#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    pub(super) struct Desktop;
    fn settings(action: &str, key: &str, value: Option<&str>) -> Result<String> {
        let mut child = Command::new("gsettings")
            .args([action, "org.gnome.system.proxy", key])
            .args(value)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while child.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                anyhow::bail!("gsettings timeout");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let output = child.wait_with_output()?;
        ensure!(
            output.status.success(),
            "Cannot access desktop proxy settings"
        );
        Ok(String::from_utf8_lossy(&output.stdout)
            .trim()
            .trim_matches('\'')
            .to_owned())
    }
    impl DesktopSettings for Desktop {
        fn read(&self) -> Result<Settings> {
            Ok(Settings {
                mode: settings("get", "mode", None)?,
                url: settings("get", "autoconfig-url", None)?,
            })
        }
        fn set(&self, url: &str) -> Result<()> {
            settings("set", "autoconfig-url", Some(url))?;
            settings("set", "mode", Some("auto"))?;
            Ok(())
        }
        fn clear(&self) -> Result<()> {
            settings("set", "mode", Some("none"))?;
            settings("reset", "autoconfig-url", None)?;
            Ok(())
        }
    }
    pub(in crate::proxy) fn refresh() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    #[derive(Default)]
    struct Mock(RefCell<String>, bool);
    impl DesktopSettings for Mock {
        fn read(&self) -> Result<Settings> {
            Ok(Settings {
                mode: if self.0.borrow().is_empty() {
                    "none"
                } else {
                    "auto"
                }
                .into(),
                url: self.0.borrow().clone(),
            })
        }
        fn set(&self, url: &str) -> Result<()> {
            self.0.replace(url.into());
            ensure!(!self.1, "partial write");
            Ok(())
        }
        fn clear(&self) -> Result<()> {
            self.0.replace(String::new());
            Ok(())
        }
    }
    #[test]
    fn foreign_pac_is_never_overwritten_or_removed() {
        let desktop = Mock::default();
        apply(&desktop, "ours", true).unwrap();
        desktop.set("foreign").unwrap();
        assert!(apply(&desktop, "ours", true).is_err());
        apply(&desktop, "ours", false).unwrap();
        assert_eq!(desktop.read().unwrap().url, "foreign");
    }
    #[test]
    fn partial_enable_is_rolled_back() {
        let desktop = Mock(RefCell::default(), true);
        assert!(apply(&desktop, "ours", true).is_err());
        assert_eq!(desktop.read().unwrap().mode, "none");
    }
}
