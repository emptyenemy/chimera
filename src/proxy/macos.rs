//! Manage the automatic proxy URL on the active macOS service.
use super::*;
use anyhow::Context as _;
const SETUP: &str = "/usr/sbin/networksetup";
pub(super) struct Desktop;
fn field<'a>(raw: &'a str, name: &str) -> Option<&'a str> {
    raw.lines()
        .find_map(|s| s.trim().strip_prefix(name).map(str::trim))
}
fn service() -> Result<String> {
    crate::dns::primary_service()
}
fn read(name: &str) -> Result<Settings> {
    let pac = crate::dns::output(SETUP, &["-getautoproxyurl", name])?;
    let url = field(&pac, "URL:").context("Could not read the automatic proxy URL")?;
    let enabled = field(&pac, "Enabled:").context("Could not read the automatic proxy state")?;
    let mode = if enabled == "Yes" {
        "auto"
    } else {
        ensure!(enabled == "No", "Unexpected automatic proxy state");
        let mut mode = "none";
        for check in [
            "-getwebproxy",
            "-getsecurewebproxy",
            "-getsocksfirewallproxy",
            "-getproxyautodiscovery",
        ] {
            let text = crate::dns::output(SETUP, &[check, name])?;
            if text
                .lines()
                .any(|s| s.ends_with(": Yes") || s.ends_with(": On"))
            {
                mode = "manual";
                break;
            }
        }
        mode
    };
    Ok(Settings {
        mode: mode.into(),
        url: if matches!(url, "(null)" | "None") {
            String::new()
        } else {
            url.into()
        },
    })
}
impl DesktopSettings for Desktop {
    fn read(&self) -> Result<Settings> {
        read(&service()?)
    }
    fn set(&self, url: &str) -> Result<()> {
        let name = service()?;
        let current = read(&name)?;
        ensure!(
            current.mode == "none" && (current.url.is_empty() || current.url == url),
            "Proxy settings changed"
        );
        crate::dns::output(SETUP, &["-setautoproxyurl", &name, url])?;
        Ok(())
    }
    fn clear(&self) -> Result<()> {
        let name = service()?;
        crate::dns::output(SETUP, &["-setautoproxystate", &name, "off"])?;
        Ok(())
    }
}
pub(in crate::proxy) fn refresh() {}
