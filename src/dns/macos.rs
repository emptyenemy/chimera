//! macOS network services have user-visible names independent of BSD device names.
use super::output;
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::net::IpAddr;

const SETUP: &str = "/usr/sbin/networksetup";
fn services(raw: &str) -> Vec<(&str, &str)> {
    let mut name = None;
    let mut entries = vec![];
    for line in raw.lines().map(str::trim) {
        if let Some((_, tail)) = line.split_once("Device: ") {
            if let Some(service) = name.take()
                && let Some(device) = tail.strip_suffix(')')
                && device.bytes().all(|c| c.is_ascii_alphanumeric())
                && !device.is_empty()
            {
                entries.push((service, device));
            }
        } else if let Some((n, s)) = line.strip_prefix('(').and_then(|v| v.split_once(") ")) {
            name = (n.parse::<u32>().is_ok() && !s.starts_with(['*', '-']) && !s.is_empty())
                .then_some(s);
        }
    }
    entries
}
fn service_names() -> Result<Vec<(u32, String, String)>> {
    let raw = output(SETUP, &["-listnetworkserviceorder"])?;
    let mut names = vec![];
    for (name, device) in services(&raw) {
        let dev = std::ffi::CString::new(device)?;
        // SAFETY: dev is a NUL-terminated device name for the duration of this call.
        let index = unsafe { libc::if_nametoindex(dev.as_ptr()) };
        if index > 0 {
            names.push((index, name.into(), device.into()));
        }
    }
    Ok(names)
}
fn service(index: u32) -> Result<(String, String)> {
    let mut found = service_names()?.into_iter().filter(|v| v.0 == index);
    let (_, name, device) = found.next().context("Network interface no longer exists")?;
    ensure!(
        found.next().is_none(),
        "Multiple network services use the same device"
    );
    Ok((name, device))
}
pub(crate) fn primary_service() -> Result<String> {
    let route = output("/sbin/route", &["-n", "get", "default"])?;
    let device = route
        .lines()
        .find_map(|s| s.trim().strip_prefix("interface: "))
        .context("No default network interface")?;
    let mut found = service_names()?.into_iter().filter(|v| v.2 == device);
    let (_, name, _) = found
        .next()
        .context("No network service on primary device")?;
    ensure!(found.next().is_none(), "Ambiguous network service");
    Ok(name)
}
fn dns(name: &str) -> Result<Vec<IpAddr>> {
    let raw = output(SETUP, &["-getdnsservers", name])?;
    if raw.starts_with("There aren't any DNS Servers set on ") {
        return Ok(vec![]);
    }
    ensure!(!raw.is_empty(), "Cannot read DNS servers");
    raw.split_whitespace().map(|s| Ok(s.parse()?)).collect()
}
pub fn adapters() -> Result<Vec<Value>> {
    let mut rows = vec![];
    for (index, name, device) in service_names()? {
        let text = output("/sbin/ifconfig", &[&device])?;
        let ipv4 = text
            .lines()
            .filter_map(|s| s.trim().strip_prefix("inet ")?.split_whitespace().next())
            .collect::<Vec<_>>();
        let mac = text
            .lines()
            .find_map(|s| s.trim().strip_prefix("ether "))
            .unwrap_or_default();
        let up = text.lines().any(|s| s.trim() == "status: active") || !ipv4.is_empty();
        rows.push(json!({"index":index,"name":name,"desc":device,"guid":device,"status":if up{"Up"}else{"Disconnected"},"physical":device.starts_with("en"),"mac":mac,"speed":"","ipv4":ipv4,"dns":dns(&name)?}));
    }
    Ok(rows)
}
pub fn snapshot(index: u32) -> Result<Value> {
    let (name, device) = service(index)?;
    let addresses = dns(&name)?;
    Ok(
        json!({"name":name,"profile":name,"guid":device,"dns":addresses,"static":!addresses.is_empty()}),
    )
}
fn apply(index: u32, before: &Value, addresses: &[IpAddr]) -> Result<()> {
    let (name, device) = service(index)?;
    ensure!(
        before["profile"] == name && before["guid"] == device,
        "Network service has changed"
    );
    let values = addresses
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let mut args = vec!["-setdnsservers", name.as_str()];
    if values.is_empty() {
        args.push("Empty");
    } else {
        args.extend(values.iter().map(String::as_str));
    }
    output(SETUP, &args)?;
    ensure!(dns(&name)? == addresses, "DNS settings were not accepted");
    Ok(())
}
pub fn set(index: u32, before: &Value, addresses: &[IpAddr], _doh: &str) -> Result<bool> {
    apply(index, before, addresses)?;
    Ok(false)
}
pub fn reset(index: u32, before: &Value) -> Result<()> {
    apply(index, before, &[])
}
pub fn restore(index: u32, previous: &Value) -> Result<()> {
    let saved: Vec<IpAddr> = serde_json::from_value(previous["dns"].clone())?;
    apply(index, previous, &saved)
}
fn cached_names(raw: &str) -> Result<Vec<String>> {
    let mut names = vec![];
    for line in raw.lines().map(str::trim) {
        if let Some(name) = line
            .strip_prefix("name:")
            .or_else(|| line.strip_prefix("h_name:"))
        {
            let name = name.trim();
            if !name.is_empty() && !name.contains(char::is_whitespace) {
                names.push(name.to_string());
            }
        }
    }
    ensure!(
        !names.is_empty() || raw.trim().is_empty() || raw.contains("0 entries"),
        "Host entries unavailable in this macOS DNS cache"
    );
    Ok(names)
}
pub fn cache() -> Result<Vec<String>> {
    if !crate::is_admin() {
        bail!("macOS requires administrator rights to read DNS cache entries")
    }
    cached_names(&output(
        "/usr/bin/dscacheutil",
        &["-cachedump", "-entries", "host"],
    )?)
}
pub fn flush() -> Result<()> {
    output("/usr/bin/dscacheutil", &["-flushcache"])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_only_cache_names() {
        assert_eq!(
            super::cached_names("name: cdn.example.net\nip_address: 192.0.2.1").unwrap(),
            ["cdn.example.net"]
        );
        assert!(super::cached_names("Access denied").is_err());
    }
    #[test]
    fn pairs_devices_and_rejects_disabled_or_malformed_services() {
        let text = "(1) Office Wi-Fi\n(Hardware Port: Wi-Fi, Device: en0)\n(*) VPN\n(Hardware Port: VPN, Device: utun3)\n(2) Ethernet\n(Hardware Port: USB LAN, Device: en5)";
        assert_eq!(
            super::services(text),
            [("Office Wi-Fi", "en0"), ("Ethernet", "en5")]
        );
    }
}
