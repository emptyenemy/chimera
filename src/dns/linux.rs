//! systemd-resolved for discovery and cache, NetworkManager for changing the
//! active connection. Always address profiles by UUID, never by display name.
use super::output;
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::path::Path;

const FIELDS: [&str; 4] = [
    "ipv4.dns",
    "ipv6.dns",
    "ipv4.ignore-auto-dns",
    "ipv6.ignore-auto-dns",
];

fn links(raw: &str) -> BTreeMap<&str, Vec<&str>> {
    let mut result = BTreeMap::new();
    let mut device = None;
    for line in raw.lines() {
        // resolvectl dns
        if let Some((_, entry)) = line.strip_prefix("Link ").and_then(|v| v.split_once(" ("))
            && let Some((name, addresses)) = entry.split_once("):")
        {
            result.insert(name, addresses.split_whitespace().collect::<Vec<_>>());
        }
        // NetworkManager systems without systemd-resolved.
        if let Some(name) = line.strip_prefix("GENERAL.DEVICE:") {
            device = Some(name.trim());
        } else if let Some(name) = device
            && let Some((key, value)) = line.split_once(':')
            && (key.starts_with("IP4.DNS") || key.starts_with("IP6.DNS"))
            && value.trim().parse::<IpAddr>().is_ok()
        {
            result.entry(name).or_default().push(value.trim());
        }
    }
    result
}

fn parse_adapters(records: Vec<Value>, dns: &str, sys: &Path) -> Vec<Value> {
    let links = links(dns);
    records
        .iter()
        .filter_map(|item| {
            let name = item["ifname"].as_str()?;
            if name == "lo" || name.contains('/') || matches!(name, "" | "." | "..") {
                return None;
            }
            let path = sys.join(name);
            let speed = match fs::read_to_string(path.join("speed"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
            {
                Some(n) if n >= 1000 => format!("{} Gbps", n as f64 / 1000.0),
                Some(n) if n > 0 => format!("{n} Mbps"),
                _ => String::new(),
            };
            let ipv4: Vec<_> = item["addr_info"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|addr| addr["family"] == "inet")
                .filter_map(|addr| addr["local"].as_str())
                .collect();
            Some(json!({
                "index":item["ifindex"].as_u64()?, "name":name, "desc":name, "guid":name,
                "status":if item["operstate"]=="UP" {"Up"}else{"Disconnected"},
                "physical":path.join("device").exists(),
                "mac":item["address"].as_str().unwrap_or("").replace(':',"-").to_ascii_uppercase(),
                "speed":speed, "ipv4":ipv4, "dns":links.get(name).cloned().unwrap_or_default()
            }))
        })
        .collect()
}

pub fn adapters() -> Result<Vec<Value>> {
    let Ok(data) = output("ip", &["-j", "address", "show"]) else {
        return Ok(vec![]);
    };
    let dns = output("resolvectl", &["dns"])
        .or_else(|_| {
            nmcli(&[
                "--terse",
                "--fields",
                "GENERAL.DEVICE,IP4.DNS,IP6.DNS",
                "device",
                "show",
            ])
        })
        .unwrap_or_default();
    Ok(parse_adapters(
        serde_json::from_str(&data)?,
        &dns,
        Path::new("/sys/class/net"),
    ))
}

fn parse_cache(raw: &str) -> Result<Vec<String>> {
    let scopes: Vec<Value> = serde_json::from_str(raw)?;
    Ok(scopes
        .iter()
        .flat_map(|scope| scope["cache"].as_array().into_iter().flatten())
        .filter(|entry| entry["key"]["type"] != 12)
        .filter_map(|entry| entry["key"]["name"].as_str().map(str::to_owned))
        .collect())
}
pub fn cache() -> Result<Vec<String>> {
    parse_cache(&output(
        "resolvectl",
        &["--no-ask-password", "--json=short", "show-cache"],
    )?)
}
pub fn flush() -> Result<()> {
    output("resolvectl", &["--no-ask-password", "flush-caches"])?;
    Ok(())
}

fn nmcli(args: &[&str]) -> Result<String> {
    let mut command = vec!["--escape", "no", "--wait", "12"];
    command.extend(args);
    output("nmcli", &command)
}

fn connection(index: u32) -> Result<(String, String)> {
    let mut name = [0; libc::IF_NAMESIZE];
    // SAFETY: if_indextoname writes at most IF_NAMESIZE bytes, including NUL.
    let ptr = unsafe { libc::if_indextoname(index, name.as_mut_ptr()) };
    ensure!(!ptr.is_null(), "Network adapter {index} not found");
    // SAFETY: successful if_indextoname NUL-terminated the local array.
    let name = unsafe { std::ffi::CStr::from_ptr(ptr) }
        .to_str()?
        .to_owned();
    ensure!(!name.starts_with('-'), "Invalid network adapter name");
    let profile = nmcli(&["-g", "GENERAL.CON-UUID", "device", "show", &name])?;
    ensure!(
        profile.len() == 36
            && profile
                .bytes()
                .enumerate()
                .all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }),
        "No active NetworkManager connection on {name}"
    );
    Ok((name, profile))
}
fn field(profile: &str, key: &str) -> Result<String> {
    nmcli(&["-g", key, "connection", "show", "uuid", profile])
}

fn validate(values: &[String; 4]) -> Result<()> {
    for (i, servers) in values[..2].iter().enumerate() {
        for value in servers
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
        {
            let addr = value
                .parse::<IpAddr>()
                .context("Invalid NetworkManager DNS address")?;
            ensure!(addr.is_ipv4() == (i == 0), "Incorrect DNS address family");
        }
    }
    ensure!(
        values[2..]
            .iter()
            .all(|s| matches!(s.as_str(), "yes" | "no")),
        "Invalid NetworkManager DNS settings"
    );
    Ok(())
}

pub fn snapshot(index: u32) -> Result<Value> {
    let (name, profile) = connection(index)?;
    let mut settings = [String::new(), String::new(), String::new(), String::new()];
    for (value, field_name) in settings.iter_mut().zip(FIELDS) {
        *value = field(&profile, field_name)?;
    }
    validate(&settings)?;
    let dns: Vec<_> = settings[..2]
        .iter()
        .flat_map(|value| {
            value
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|s| !s.is_empty())
        })
        .collect();
    Ok(
        json!({"name":name,"profile":profile,"settings":settings,"dns":dns,
        "static":settings[2..].iter().any(|s|s=="yes")}),
    )
}

fn values(addresses: &[IpAddr], methods: [String; 2]) -> Result<[String; 4]> {
    let mut out = [
        "".to_owned(),
        "".to_owned(),
        "no".to_owned(),
        "no".to_owned(),
    ];
    for (i, method) in methods.iter().enumerate() {
        if matches!(
            method.as_str(),
            "disabled" | "ignore" | "link-local" | "shared"
        ) {
            continue;
        }
        out[i] = addresses
            .iter()
            .filter(|ip| ip.is_ipv4() == (i == 0))
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        out[i + 2] = "yes".to_string();
    }
    ensure!(
        !out[0].is_empty() || !out[1].is_empty(),
        "No DNS server for an enabled address family"
    );
    Ok(out)
}

fn modify(profile: &str, settings: &[String; 4]) -> Result<()> {
    let mut args = vec!["connection", "modify", "uuid", profile];
    for (key, value) in FIELDS.iter().zip(settings) {
        args.extend([*key, value.as_str()]);
    }
    nmcli(&args)?;
    Ok(())
}
fn apply(index: u32, before: &Value, settings: &[String; 4]) -> Result<()> {
    validate(settings)?;
    let previous: [String; 4] = serde_json::from_value(before["settings"].clone())?;
    validate(&previous)?;
    let (name, profile) = connection(index)?;
    ensure!(
        before["profile"] == profile,
        "The active NetworkManager connection changed"
    );
    modify(&profile, settings)?;
    if let Err(failure) = nmcli(&["device", "reapply", &name]) {
        modify(&profile, &previous)
            .with_context(|| format!("Reapply failed ({failure}); rollback also failed"))?;
        bail!("NetworkManager could not reapply {name}: {failure}");
    }
    Ok(())
}
pub fn set(index: u32, before: &Value, addresses: &[IpAddr], _doh: &str) -> Result<bool> {
    let profile = before["profile"]
        .as_str()
        .context("Missing connection profile")?;
    let methods = [
        field(profile, "ipv4.method")?,
        field(profile, "ipv6.method")?,
    ];
    apply(index, before, &values(addresses, methods)?)?;
    Ok(false)
}
pub fn reset(index: u32, before: &Value) -> Result<()> {
    apply(
        index,
        before,
        &["".into(), "".into(), "no".into(), "no".into()],
    )
}
pub fn restore(index: u32, previous: &Value) -> Result<()> {
    let current = snapshot(index)?;
    ensure!(
        current["profile"] == previous["profile"],
        "The active NetworkManager connection changed"
    );
    let settings: [String; 4] = serde_json::from_value(previous["settings"].clone())?;
    apply(index, &current, &settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loopback_is_ignored_and_links_are_matched_by_name() {
        let sys = tempfile::tempdir().unwrap();
        fs::create_dir_all(sys.path().join("eth0/device")).unwrap();
        fs::write(sys.path().join("eth0/speed"), "1000\n").unwrap();
        let data = parse_adapters(
            vec![
                json!({"ifindex":1,"ifname":"lo"}),
                json!({"ifindex":2,"ifname":"eth0","operstate":"UP","address":"aa:bb:cc:dd:ee:ff",
                "addr_info":[{"family":"inet","local":"192.0.2.2"},{"family":"inet6","local":"::2"}]}),
            ],
            "Global: 8.8.8.8\nLink 2 (eth0): 1.1.1.1 2606:4700:4700::1111\n",
            sys.path(),
        );
        assert_eq!(
            json!(data),
            json!([{"index":2,"name":"eth0","desc":"eth0","status":"Up",
            "physical":true,"mac":"AA-BB-CC-DD-EE-FF","speed":"1 Gbps","ipv4":["192.0.2.2"],
            "dns":["1.1.1.1","2606:4700:4700::1111"],"guid":"eth0"}])
        );
    }
    #[test]
    fn networkmanager_dns_includes_both_families_and_separates_devices() {
        let text = "GENERAL.DEVICE:eth0\nIP4.DNS[1]:1.1.1.1\nIP6.DNS[1]:2001:db8::1\nGENERAL.DEVICE:wlan0\nIP4.DNS[1]:9.9.9.9";
        let names = links(text);
        assert_eq!(names["eth0"], ["1.1.1.1", "2001:db8::1"]);
        assert_eq!(names["wlan0"], ["9.9.9.9"]);
    }
    #[test]
    fn filters_ptr_cache_entries() {
        let raw = r#"[{"cache":[{"key":{"name":"www.example.org","type":1}},{"key":{"name":"ptr","type":12}}]}]"#;
        assert_eq!(parse_cache(raw).unwrap(), ["www.example.org"]);
    }
    #[test]
    fn disabled_address_families_are_preserved() {
        let ip = ["192.0.2.1".parse().unwrap(), "2001:db8::1".parse().unwrap()];
        let methods = ["auto".into(), "disabled".into()];
        assert_eq!(
            values(&ip, methods.clone()).unwrap(),
            ["192.0.2.1", "", "yes", "no"]
        );
        assert!(values(&ip[1..], methods).is_err());
    }
    #[test]
    fn untrusted_snapshots_cannot_inject_commands() {
        for bad in ["--help", "dns", "2001:db8::1", "1.2.3.4;echo"] {
            assert!(validate(&[bad.into(), "".into(), "no".into(), "yes".into()]).is_err());
        }
        assert!(validate(&["1.2.3.4".into(), "".into(), "no".into(), "0".into()]).is_err());
    }
}
