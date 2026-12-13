//! Native adapter discovery. PowerShell is used only for changing DNS, reading
//! cache entries or as a fallback on systems where IP Helper is unavailable.
use super::command_output;
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::ffi::CStr;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr};
use windows_sys::Win32::{
    Foundation::ERROR_BUFFER_OVERFLOW,
    NetworkManagement::IpHelper::*,
    Networking::WinSock::{AF_INET, SOCKADDR_IN, SOCKET_ADDRESS},
};
use winreg::{RegKey, enums::HKEY_LOCAL_MACHINE};

fn ps(script: &str) -> Result<String> {
    ps_with_template(script, "")
}

fn ps_with_template(script: &str, template: &str) -> Result<String> {
    let program =
        std::path::PathBuf::from(std::env::var_os("SystemRoot").context("Missing SystemRoot")?)
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let script = format!(
        "$ErrorActionPreference='Stop'; [Console]::OutputEncoding=[Text.Encoding]::UTF8; {script}"
    );
    command_output(
        std::process::Command::new(program)
            .env("CHIMERA_DOH_TEMPLATE", template)
            .args(["-NoProfile", "-NonInteractive", "-Command", &script]),
    )
}

fn ps_json(script: &str) -> Result<Vec<Value>> {
    let raw = ps(script)?;
    if raw.is_empty() {
        return Ok(vec![]);
    }
    Ok(match serde_json::from_str(&raw)? {
        Value::Array(v) => v,
        Value::Null => vec![],
        one => vec![one],
    })
}

pub fn cache() -> Result<Vec<String>> {
    Ok(ps_json("Get-DnsClientCache | Where-Object { $_.Type -ne 12 } | Select-Object -ExpandProperty Entry | ConvertTo-Json -Compress")?
        .into_iter().filter_map(|s|s.as_str().map(str::to_owned)).collect())
}
pub fn flush() -> Result<()> {
    ps("Clear-DnsClientCache")?;
    Ok(())
}

fn physical(guid: &str) -> bool {
    let path = format!(
        r"SYSTEM\CurrentControlSet\Control\Network\{{4d36e972-e325-11ce-bfc1-08002be10318}}\{guid}\Connection"
    );
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(path)
        .and_then(|key| key.get_value::<String, _>("PnpInstanceId"))
        .is_ok_and(|id| {
            let id = id.to_uppercase();
            !id.starts_with("ROOT\\") && !id.starts_with("SWD\\")
        })
}

fn speed(bps: u64) -> String {
    for (factor, unit) in [
        (1_000_000_000, "Gbps"),
        (1_000_000, "Mbps"),
        (1_000, "Kbps"),
    ] {
        if bps >= factor {
            let rate = format!("{:.1}", bps as f64 / factor as f64);
            return format!("{} {unit}", rate.trim_end_matches(".0"));
        }
    }
    format!("{bps} bps")
}

unsafe fn wide(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: caller passes an IP Helper string valid until its buffer is freed.
    unsafe {
        let mut len = 0;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}
unsafe fn ipv4(address: &SOCKET_ADDRESS) -> Option<String> {
    let ptr = address.lpSockaddr;
    if ptr.is_null() || address.iSockaddrLength < size_of::<SOCKADDR_IN>() as i32 {
        return None;
    }
    // SAFETY: IP Helper supplies aligned sockaddr records with a length and family.
    unsafe {
        if (*ptr).sa_family != AF_INET {
            return None;
        }
        let ip = (*ptr.cast::<SOCKADDR_IN>()).sin_addr.S_un.S_addr;
        Some(Ipv4Addr::from(ip.to_ne_bytes()).to_string())
    }
}
fn native_adapters() -> Result<Vec<Value>> {
    let mut size = 15_000u32;
    for _ in 0..5 {
        // Native alignment is essential for the linked structures stored in this buffer.
        let mut buf = vec![
            IP_ADAPTER_ADDRESSES_LH::default();
            (size as usize).div_ceil(size_of::<IP_ADAPTER_ADDRESSES_LH>())
        ];
        let mut node = buf.as_mut_ptr();
        // SAFETY: size bytes available, API owns the list layout, buffer stays
        // live and unchanged until all fields have been copied to owned values.
        unsafe {
            let status = GetAdaptersAddresses(
                0,
                GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST,
                std::ptr::null(),
                node,
                &mut size,
            );
            if status == ERROR_BUFFER_OVERFLOW {
                continue;
            }
            ensure!(status == 0, "GetAdaptersAddresses failed ({status})");
            let mut result = vec![];
            while let Some(adapter) = node.as_ref() {
                node = adapter.Next;
                if adapter.IfType == IF_TYPE_SOFTWARE_LOOPBACK {
                    continue;
                }
                let mut ips = vec![];
                let mut entry = adapter.FirstUnicastAddress;
                while let Some(item) = entry.as_ref() {
                    ips.extend(ipv4(&item.Address));
                    entry = item.Next;
                }
                let mut dns = vec![];
                let mut entry = adapter.FirstDnsServerAddress;
                while let Some(item) = entry.as_ref() {
                    dns.extend(ipv4(&item.Address));
                    entry = item.Next;
                }
                let guid = if adapter.AdapterName.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(adapter.AdapterName.cast())
                        .to_string_lossy()
                        .into_owned()
                };
                let mac = adapter
                    .PhysicalAddress
                    .iter()
                    .take(adapter.PhysicalAddressLength as usize)
                    .map(|b| format!("{b:02X}"))
                    .collect::<Vec<_>>()
                    .join("-");
                result.push(
                    json!({"index":adapter.Anonymous1.Anonymous.IfIndex,"guid":guid,
                    "name":wide(adapter.FriendlyName),"desc":wide(adapter.Description),
                    "status":match adapter.OperStatus {1=>"Up",6=>"Not Present",_=>"Disconnected"},
                    "mac":mac,"physical":physical(&guid),"speed":speed(adapter.TransmitLinkSpeed),
                    "ipv4":ips,"dns":dns}),
                );
            }
            return Ok(result);
        }
    }
    bail!("Network adapter list kept changing")
}

pub fn adapters() -> Result<Vec<Value>> {
    native_adapters().or_else(|_|ps_json(r#"
Get-NetAdapter | ForEach-Object {
  $d = Get-DnsClientServerAddress -InterfaceIndex $_.ifIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue
  $ip = Get-NetIPAddress -InterfaceIndex $_.ifIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue
  [pscustomobject]@{index=$_.ifIndex; name=$_.Name; desc=$_.InterfaceDescription; status=[string]$_.Status;
    physical=(-not $_.Virtual); mac=$_.MacAddress; speed=[string]$_.LinkSpeed; ipv4=@($ip.IPAddress);
    dns=@($d.ServerAddresses); guid=[string]$_.InterfaceGuid}
} | ConvertTo-Json -Depth 3"#))
}

fn static_servers(guid: &str, service: &str) -> Result<Vec<IpAddr>> {
    let path = format!(r"SYSTEM\CurrentControlSet\Services\{service}\Parameters\Interfaces\{guid}");
    let raw = match RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(path)
        .and_then(|key| key.get_value::<String, _>("NameServer"))
    {
        Ok(raw) => raw,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    Ok(raw
        .split(|c: char| c == ',' || c.is_whitespace() || c == ';')
        .filter(|s| !s.is_empty())
        .map(str::parse)
        .collect::<std::result::Result<Vec<_>, _>>()?)
}

pub fn snapshot(index: u32) -> Result<Value> {
    let adapter = adapters()?
        .into_iter()
        .find(|a| a["index"] == index)
        .context("Network adapter not found")?;
    let guid = adapter["guid"]
        .as_str()
        .filter(|g| !g.is_empty())
        .context("Missing adapter GUID")?;
    let mut servers = static_servers(guid, "Tcpip")?;
    servers.extend(static_servers(guid, "Tcpip6")?);
    let mut state = json!({"guid":guid,"static":!servers.is_empty(),"dns":servers});
    if servers.is_empty() {
        state["dns"] = adapter["dns"].clone();
    }
    Ok(state)
}

fn set_addresses(index: u32, addresses: &[IpAddr], doh: &str) -> Result<()> {
    ensure!(crate::is_admin(), "Administrator privileges required");
    let mut script = String::new();
    if !doh.is_empty() {
        let template = url::Url::parse(doh).map_err(|_| anyhow::anyhow!("Invalid DoH template"))?;
        ensure!(
            template.scheme() == "https"
                && template.host().is_some()
                && template.username().is_empty()
                && template.password().is_none(),
            "Invalid DoH template"
        );
        // A private DoH token must never appear in the process command line
        // or become PowerShell source code.
        for ip in addresses {
            let options = format!(
                "-ServerAddress '{ip}' -DohTemplate $env:CHIMERA_DOH_TEMPLATE -AllowFallbackToUdp $false -AutoUpgrade $true"
            );
            script.push_str(&format!("if (Get-DnsClientDohServerAddress -ServerAddress '{ip}' -ErrorAction SilentlyContinue) {{Set-DnsClientDohServerAddress {options}}} else {{Add-DnsClientDohServerAddress {options}}}; "));
        }
    }
    script.push_str(&format!(
        "Set-DnsClientServerAddress -InterfaceIndex {index} "
    ));
    if addresses.is_empty() {
        script.push_str("-ResetServerAddresses");
    } else {
        let ips = addresses
            .iter()
            .map(|ip| format!("'{ip}'"))
            .collect::<Vec<_>>()
            .join(",");
        script.push_str(&format!("-ServerAddresses {ips}"));
    }
    script.push_str("; Clear-DnsClientCache -ErrorAction SilentlyContinue");
    ps_with_template(&script, doh)?;
    Ok(())
}
pub fn set(index: u32, _before: &Value, addresses: &[IpAddr], doh: &str) -> Result<bool> {
    set_addresses(index, addresses, doh)?;
    Ok(!doh.is_empty())
}
pub fn reset(index: u32, _before: &Value) -> Result<()> {
    set_addresses(index, &[], "")
}
pub fn restore(index: u32, previous: &Value) -> Result<()> {
    if let Some(guid) = previous["guid"].as_str() {
        ensure!(snapshot(index)?["guid"] == guid, "Network adapter changed");
    }
    let servers: Vec<IpAddr> = if previous["static"] == true {
        serde_json::from_value(previous["dns"].clone())?
    } else {
        vec![]
    };
    set_addresses(index, &servers, "")
}
