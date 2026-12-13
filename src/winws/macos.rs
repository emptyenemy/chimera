//! Darwin integration for Flowseal's utunws. Only touch the interface created
//! by our child and a new per-process PF anchor. No shared launch scripts.
use super::validate_game_range;
use anyhow::{Context as _, Result, bail, ensure};
use std::io::Write;
use std::net::Ipv4Addr;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn run(program: &str, args: &[&str], input: Option<&str>) -> Result<String> {
    let mut child = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(data) = input {
        let written = child
            .stdin
            .take()
            .context("Missing PF input")?
            .write_all(data.as_bytes());
        if let Err(error) = written {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error.into());
        }
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{program} timed out");
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    let result = child.wait_with_output()?;
    ensure!(
        result.status.success(),
        "{program} failed: {}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(format!(
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    ))
}
fn route() -> Result<(String, Ipv4Addr)> {
    let raw = run("/sbin/route", &["-n", "get", "default"], None)?;
    let value = |name: &str| {
        raw.lines()
            .find_map(|s| s.trim().strip_prefix(name).map(str::trim))
    };
    let dev = value("interface:").context("No physical interface")?;
    ensure!(
        dev.starts_with("en") && dev[2..].parse::<u16>().is_ok(),
        "A physical default route is required"
    );
    Ok((
        dev.to_owned(),
        value("gateway:").context("No IPv4 gateway")?.parse()?,
    ))
}
fn gateway(gw: Ipv4Addr) -> Result<String> {
    let ip = gw.to_string();
    let arp = run("/usr/sbin/arp", &["-n", &ip], None)?;
    let mac = arp
        .split_once(" at ")
        .and_then(|(_, s)| s.split_whitespace().next())
        .context("Gateway MAC unavailable")?;
    let parts = mac
        .split(':')
        .map(|v| u8::from_str_radix(v, 16).map(|n| format!("{n:02x}")))
        .collect::<Result<Vec<_>, _>>()?;
    ensure!(parts.len() == 6, "Invalid gateway MAC");
    Ok(parts.join(":"))
}

/// Keep the arguments accepted by the portable engine separate from the
/// platform's port selectors. The app supplies explicit defaults for Mac profiles.
pub(super) fn split(args: Vec<String>) -> Result<(Vec<String>, String)> {
    let mut rules = String::new();
    let mut native = vec![];
    let mut ports = [Vec::new(), Vec::new()];
    for arg in args {
        match arg.split_once('=') {
            Some(("--wf-tcp" | "--wf-tcp-out", v)) => ports[0].push(validate_game_range(v)?),
            Some(("--wf-udp" | "--wf-udp-out", v)) => ports[1].push(validate_game_range(v)?),
            _ if arg.starts_with("--wf-") => bail!("Unsupported macOS capture filter"),
            _ => native.push(arg),
        }
    }
    for (proto, values) in ["tcp", "udp"].into_iter().zip(ports) {
        if values.is_empty() {
            continue;
        }
        let ports = values.join(",").replace('-', ":");
        rules.push_str(&format!("pass out quick route-to (@IFACE@ 10.77.0.2) inet proto {proto} from any to any port {{ {ports} }} user {{ >root }} no state\n"));
    }
    ensure!(!rules.is_empty(), "Missing macOS capture ports");
    Ok((native, rules))
}

pub(super) struct Capture {
    interface: String,
    original: (String, Ipv4Addr),
    anchor: String,
    token: Option<String>,
    loaded: bool,
    rules: String,
}
impl Capture {
    pub(super) fn prepare(cmd: &mut Command, rules: &str) -> Result<Self> {
        let original = route()?;
        let mac = gateway(original.1)?;
        let names = run("/sbin/ifconfig", &["-l"], None)?;
        let n = (50..=99)
            .find(|n| {
                !names
                    .split_whitespace()
                    .any(|name| name == format!("utun{n}"))
            })
            .context("No available utun slot")?;
        let interface = format!("utun{n}");
        cmd.env("ZAPRET_IFACE", &original.0)
            .env("ZAPRET_GATEWAY_MAC", mac)
            .env_remove("ZAPRET_GATEWAY6_MAC")
            .env("ZAPRET_UTUN_UNIT", (n + 1).to_string());
        Ok(Self {
            anchor: format!(
                "com.apple/chimera-{}-{:x}",
                std::process::id(),
                rand::random::<u32>()
            ),
            token: None,
            loaded: false,
            original,
            rules: rules.replace("@IFACE@", &interface),
            interface,
        })
    }
    pub(super) fn activate(&mut self, child: &mut std::process::Child) -> Result<()> {
        ensure!(
            child.try_wait()?.is_none(),
            "utunws exited before interface activation"
        );
        let pf = "/sbin/pfctl";
        run(
            pf,
            &["-n", "-a", &self.anchor, "-f", "-"],
            Some(&self.rules),
        )?;
        run(
            "/sbin/ifconfig",
            &[
                &self.interface,
                "10.77.0.1",
                "10.77.0.2",
                "netmask",
                "255.255.255.255",
                "up",
            ],
            None,
        )?;
        ensure!(
            child.try_wait()?.is_none(),
            "utunws exited during activation"
        );
        let token = run(pf, &["-E"], None)?;
        self.token = Some(
            token
                .lines()
                .find_map(|s| s.trim().strip_prefix("Token :"))
                .map(str::trim)
                .filter(|v| v.parse::<u64>().is_ok())
                .context("PF enable did not return a token")?
                .to_owned(),
        );
        self.loaded = true;
        run(pf, &["-a", &self.anchor, "-f", "-"], Some(&self.rules))?;
        Ok(())
    }
    pub(super) fn unchanged(&self) -> bool {
        route().is_ok_and(|new| new == self.original)
    }
    pub(super) fn clear(&mut self) -> Result<()> {
        if self.loaded {
            run("/sbin/pfctl", &["-a", &self.anchor, "-F", "rules"], None)?;
            self.loaded = false;
        }
        if let Some(token) = &self.token {
            run("/sbin/pfctl", &["-X", token], None)?;
            self.token = None;
        }
        Ok(())
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.clear();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn profile_selection_and_game_ports_stay_in_sync() {
        let ctx = crate::Context::new(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).to_owned());
        let strategies = crate::winws::strategy::strategies(&ctx, "zapret1").unwrap();
        assert_eq!(strategies.len(), 21);
        for row in strategies {
            let args = crate::winws::strategy::lines(&ctx, row["id"].as_str().unwrap(), "zapret1")
                .unwrap();
            let args = args
                .iter()
                .map(|arg| {
                    arg.replace("{GAME_TCP_WF}", ",12000-13000")
                        .replace("{GAME_UDP_WF}", "")
                        .replace("{GAME_TCP}", "12000-13000")
                })
                .collect();
            let (native, rules) = super::split(args).unwrap();
            assert!(rules.contains("12000:13000"));
            assert!(native.iter().all(|arg| !arg.starts_with("--wf-")));
        }
    }
}
