use crate::{Context, config, hosts::resolver, providers};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::net::Ipv4Addr;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(4);
const CONTROL: &str = "example.com";
const DNSSEC_BAD: &str = "dnssec-failed.org";

fn probe_host(raw: &str) -> Result<String> {
    let bad = || anyhow::anyhow!("Invalid DNS probe domain");
    let name = idna::domain_to_ascii(raw.trim().trim_matches('.')).map_err(|_| bad())?;
    // A numeric host would make the HTTP client ignore the DNS answer.
    ensure!(host_valid(&name), bad());
    Ok(name)
}

fn host_valid(name: &str) -> bool {
    name.len() <= 253
        && matches!(url::Host::parse(name), Ok(url::Host::Domain(_)))
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

fn settings(stored: &Value, changes: &[String]) -> Result<Value> {
    let mut bypass: Vec<String> = match stored.get("bypass") {
        Some(v) => serde_json::from_value(v.clone())?,
        None => vec![],
    };
    let mut ad = stored["ad"]
        .as_str()
        .unwrap_or("doubleclick.net")
        .to_string();
    let mut flags = changes.iter();
    while let Some(flag) = flags.next() {
        let (key, value) = match flag.split_once('=') {
            Some(pair) => pair,
            None => (
                flag.as_str(),
                flags
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("Missing value for {flag}"))?
                    .as_str(),
            ),
        };
        match key {
            "--ad" => ad = value.trim().to_owned(),
            "--bypass" => {
                bypass = value
                    .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            }
            _ => bail!("Unknown DNS probe option"),
        }
    }
    if bypass.is_empty() {
        bypass.push("chatgpt.com".to_owned());
    }
    ensure!(bypass.len() <= 64, "Too many DNS probe domains");
    for domain in &mut bypass {
        *domain = probe_host(domain)?;
    }
    if !ad.is_empty() {
        ad = probe_host(&ad)?;
    }
    Ok(json!({"ad":ad,"bypass":bypass}))
}

pub(super) fn configure(ctx: &Context, changes: &[String]) -> Result<Value> {
    let spec = settings(&config::load(ctx)?["dns_probe"], changes)?;
    if !changes.is_empty() {
        config::set_values(ctx, &json!({"dns_probe":spec}))?;
    }
    Ok(spec)
}

pub(super) fn ping(ctx: &Context, id: Option<&str>) -> Result<Value> {
    let providers = if let Some(id) = id {
        vec![providers::get(ctx, id)?]
    } else {
        providers::visible_dns(ctx)?
    };
    let mut out: Vec<Value> = providers
        .iter()
        .map(|p| json!({"id":p["id"],"name":p["name"],"servers":[]}))
        .collect();
    let mut jobs = vec![];
    for (i, p) in providers.iter().enumerate() {
        for ip in super::addresses(p)? {
            jobs.push((i, ip.to_string()));
        }
    }
    // Preserve the provider/server order even if the fastest one finishes last in the list.
    for batch in jobs.chunks(16) {
        thread::scope(|scope| -> Result<()> {
            let workers: Vec<_> = batch
                .iter()
                .map(|(i, server)| {
                    (
                        *i,
                        scope.spawn(move || {
                            resolver::ping_dns(server, "www.google.com", Duration::from_secs(3))
                        }),
                    )
                })
                .collect();
            for (i, worker) in workers {
                let item = worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("DNS worker failed"))?;
                out[i]["servers"]
                    .as_array_mut()
                    .expect("initialized to []")
                    .push(item);
            }
            Ok(())
        })?;
    }
    if id.is_some() {
        Ok(out.remove(0))
    } else {
        Ok(Value::Array(out))
    }
}

type Reply = Option<(u8, Vec<Ipv4Addr>)>;
fn query(server: &str, domain: &str) -> Reply {
    let (send, recv) = mpsc::channel();
    for tcp in [false, true] {
        let tx = send.clone();
        let server = server.to_owned();
        let domain = domain.to_owned();
        thread::spawn(move || {
            if let Ok(result) = resolver::query(&domain, &server, tcp, TIMEOUT) {
                let _ = tx.send(result);
            }
        });
    }
    drop(send);
    recv.recv_timeout(TIMEOUT).ok()
}

fn http(ip: Ipv4Addr, host: &str) -> Option<u16> {
    if ip.is_private()
        || ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || !host_valid(host)
    {
        return None;
    }
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .resolve(host, (ip, 443).into())
        .build()
        .ok()?;
    Some(
        client
            .head(format!("https://{host}/"))
            .header("User-Agent", "Mozilla/5.0")
            .send()
            .ok()?
            .status()
            .as_u16(),
    )
}

fn capabilities(
    servers: &[String],
    bypass: &[String],
    ad: &str,
    lookup: impl Fn(&str, &str) -> Reply,
    request: impl Fn(Ipv4Addr, &str) -> Option<u16>,
) -> Value {
    let Some(server) = servers.iter().find(|s| lookup(s, CONTROL).is_some()) else {
        return json!({"reachable":false,"dnssec":null,"filter":null,"unblock":null,"unblock_detail":{}});
    };
    let dnssec = lookup(server, DNSSEC_BAD).map(|(rc, _)| rc == 2);
    // A timeout or SERVFAIL is inconclusive, not evidence that the site was filtered.
    let filter = if ad.is_empty() {
        None
    } else {
        lookup(server, ad).and_then(|(rc, ips)| match rc {
            3 => Some(true),
            0 => Some(ips.iter().all(|ip| ip.is_unspecified() || ip.is_loopback())),
            _ => None,
        })
    };
    let mut detail = json!({});
    for domain in bypass {
        let ok = lookup(server, domain).is_some_and(|(rc, ips)| {
            rc == 0
                && ips.into_iter().take(2).any(|ip| {
                    request(ip, domain).is_some_and(|status| !matches!(status, 403 | 451))
                })
        });
        detail[domain] = json!(ok);
    }
    let unblock = (!bypass.is_empty()).then(|| bypass.iter().all(|host| detail[host] == true));
    json!({"reachable":true,"dnssec":dnssec,"filter":filter,"unblock":unblock,"unblock_detail":detail})
}

pub(super) fn run(ctx: &Context, id: &str) -> Result<Value> {
    let provider = providers::get(ctx, id)?;
    let servers: Vec<_> = super::addresses(&provider)?
        .into_iter()
        .map(|ip| ip.to_string())
        .collect();
    let spec = configure(ctx, &[])?;
    let bypass: Vec<String> = serde_json::from_value(spec["bypass"].clone())?;
    let mut result = capabilities(
        &servers,
        &bypass,
        spec["ad"].as_str().unwrap_or(""),
        query,
        http,
    );
    result["name"] = provider["name"].clone();
    result["id"] = provider["id"].clone();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configuration_merges_partial_updates() {
        let defaults = settings(&Value::Null, &[]).unwrap();
        assert_eq!(
            defaults,
            json!({"bypass":["chatgpt.com"],"ad":"doubleclick.net"})
        );
        let changed = settings(
            &defaults,
            &[
                "--bypass".into(),
                ".A.Example; b.example , C.example".into(),
            ],
        )
        .unwrap();
        let changed = settings(&changed, &["--ad=".into()]).unwrap();
        assert_eq!(
            changed,
            json!({"bypass":["a.example","b.example","c.example"],"ad":""})
        );
        assert!(settings(&changed, &["--ad=https://invalid.example".into()]).is_err());
    }
    #[test]
    fn international_names_work_but_numeric_and_url_inputs_are_rejected() {
        assert_eq!(probe_host("ПРИМЕР.рф.").unwrap(), "xn--e1afmkfd.xn--p1ai");
        for bad in [
            "127.0.0.1",
            "127.1",
            "2130706433",
            "[::1]",
            "http://example.org",
            "a..b",
        ] {
            assert!(probe_host(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn skips_dead_servers_reports_individual_failures() {
        let result = capabilities(
            &["down".into(), "up".into()],
            &["one".into(), "two".into()],
            "ads",
            |server, host| {
                if server == "down" {
                    return None;
                }
                Some(match host {
                    DNSSEC_BAD => (2, vec![]),
                    "ads" => (0, vec![Ipv4Addr::UNSPECIFIED]),
                    _ => (0, vec![Ipv4Addr::new(192, 0, 2, 1)]),
                })
            },
            |_, host| Some(if host == "one" { 200 } else { 451 }),
        );
        assert_eq!(
            result,
            json!({"reachable":true,"dnssec":true,"filter":true,"unblock":false,
            "unblock_detail":{"one":true,"two":false}})
        );
    }
    #[test]
    fn timeouts_are_inconclusive() {
        let result = capabilities(
            &["server".into()],
            &[],
            "ads",
            |_, host| (host == CONTROL).then(|| (0, vec![])),
            |_, _| panic!(),
        );
        assert_eq!(
            result,
            json!({"reachable":true,"dnssec":null,"filter":null,"unblock":null,"unblock_detail":{}})
        );
    }
}
