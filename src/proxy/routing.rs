//! sing-box route construction. Rule files are replaced atomically so a list
//! edit never requires tearing down a healthy tunnel.
use super::{Config, parser};
use crate::{Context, atomic_write, lists, write_json};
use anyhow::{Result, ensure};
use ipnet::IpNet;
use serde_json::{Value, json};
use std::path::PathBuf;

const RULES: [&str; 4] = ["domains", "ips", "direct-domains", "direct-ips"];

fn rule_path(ctx: &Context, name: &str) -> PathBuf {
    ctx.data.join(format!("singbox-{name}.json"))
}

pub(super) fn build(ctx: &Context, cfg: &Config) -> Result<Value> {
    ensure!(
        !cfg.link.is_empty(),
        "{}",
        ctx.tr("err.proxy.manager.enter_a_proxy_link_vless_etc")
    );
    let mut parsed = parser::parse_link(&cfg.link).map_err(|e| super::translate(ctx, e))?;
    parsed["outbound"]["tag"] = json!("proxy");
    let (endpoints, mut outbounds): (Vec<Value>, Vec<Value>) =
        std::iter::once(parsed["outbound"].take())
            .chain(parsed["chain"].as_array().into_iter().flatten().cloned())
            .partition(|out| {
                parser::ENDPOINT_TYPES.contains(&out["type"].as_str().unwrap_or_default())
            });
    outbounds.push(json!({"type":"direct", "tag":"direct"}));
    let full = cfg.mode == "tun";
    let split = cfg.mode == "split";
    let resolver = if full { "dns-proxy" } else { "dns-direct" };
    let mut dns_rules = vec![json!({"rule_set":["chimera-direct-domains"], "server":"dns-direct"})];
    let mut rules = vec![json!({"action":"sniff"})];
    let inbound = if cfg.pac() {
        json!({"type":"mixed","tag":"mixed-in","listen":"127.0.0.1","listen_port":cfg.socks_port})
    } else {
        rules.push(json!({"protocol":"dns","action":"hijack-dns"}));
        rules.push(json!({"ip_is_private":true,"outbound":"direct"}));
        let mut tun = json!({"type":"tun","tag":"tun-in", "address":["172.18.0.1/30"],
            "auto_route":true,"strict_route":true,"stack":"system","mtu":9000});
        if cfg.tun_ipv6 {
            tun["address"] = json!(["172.18.0.1/30", "fdfe:dcba:9876::1/126"]);
            tun["route_exclude_address"] = json!(["::/0"]);
        }
        tun
    };
    rules.push(
        json!({"rule_set":["chimera-direct-domains","chimera-direct-ips"], "outbound":"direct"}),
    );
    if split && !cfg.apps.is_empty() {
        dns_rules.push(json!({"process_name":cfg.apps,"server":"dns-proxy"}));
        rules.push(json!({"process_name":cfg.apps,"outbound":"proxy"}));
    }
    if !full {
        dns_rules.push(json!({"rule_set":["chimera-domains"],"server":"dns-proxy"}));
        for tag in ["chimera-domains", "chimera-ips"] {
            rules.push(json!({"rule_set":[tag], "outbound":"proxy"}));
        }
    }
    let references = RULES.map(|name| {
        json!({"type":"local","format":"source",
        "tag":format!("chimera-{name}"),"path":rule_path(ctx,name)})
    });
    let mut config = json!({
        "log":{"level":"info","timestamp":true},
        "dns":{
            "servers":[{"tag":"dns-proxy","type":"https","server":"1.1.1.1","detour":"proxy"},
                       {"tag":"dns-direct","type":"local"}],
            "rules":dns_rules, "final":resolver, "strategy":"prefer_ipv4"
        },
        "inbounds":[inbound], "outbounds":outbounds,
        "route":{"rule_set":references,"rules":rules,"final":if full {"proxy"} else {"direct"},
                 "default_domain_resolver":{"server":resolver}}
    });
    if !cfg.pac() {
        config["dns"]["reverse_mapping"] = json!(true);
        config["route"]["auto_detect_interface"] = json!(true);
    }
    if split {
        config["route"]["find_process"] = json!(true);
    }
    if !endpoints.is_empty() {
        config["endpoints"] = json!(endpoints);
    }
    Ok(config)
}

pub(super) fn write_rules(ctx: &Context, cfg: &Config) -> Result<()> {
    let (domains, ips) = lists::split_lists(ctx, &cfg.lists)?;
    let names = super::filter_lists(ctx, cfg.direct())?;
    let (direct_domains, direct_ips) = lists::split_lists(ctx, &names)?;
    for (name, items) in RULES
        .into_iter()
        .zip([&domains, &ips, &direct_domains, &direct_ips])
    {
        // Empty source rules are invalid in sing-box. Use reserved, non-routable values.
        let (key, placeholder) = if name.ends_with("domains") {
            ("domain_suffix", "chimera.invalid")
        } else {
            ("ip_cidr", "203.0.113.113/32")
        };
        let values = if items.is_empty() {
            json!([placeholder])
        } else {
            json!(items)
        };
        write_json(
            &rule_path(ctx, name),
            &json!({"version":3,"rules":[{(key):values}]}),
        )?;
    }
    if cfg.pac() {
        let pac = make_pac(&domains, &ips, cfg.socks_port);
        atomic_write(&ctx.data.join("proxy.pac"), pac.as_bytes())?;
    }
    Ok(())
}

fn make_pac(domains: &[String], ips: &[String], port: u16) -> String {
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for net in ips.iter().filter_map(|s| s.parse::<IpNet>().ok()) {
        match net {
            IpNet::V4(n) => v4.push((n.network(), n.netmask())),
            IpNet::V6(n) if n.prefix_len() == 128 => v6.push(n.network()),
            _ => {}
        }
    }
    // isInNet resolves hostnames. Invoke it only for literal IPv4 addresses.
    // JSON quoting also prevents user list entries from injecting PAC code.
    format!(
        r#"function FindProxyForURL(url, host) {{
  var P = "SOCKS5 127.0.0.1:{port}; DIRECT";
  var d = {domains};
  var x = {v6};
  var n = {v4};
  host = host.toLowerCase().replace(/^\[|\]$|\.$/g, "");
  for (var i = 0; i < d.length; ++i) {{
    if (host === d[i] || host.slice(-(d[i].length + 1)) === "." + d[i]) return P;
  }}
  for (var j = 0; j < x.length; ++j) if (host === x[j]) return P;
  if (/^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$/.test(host)) {{
    for (var k = 0; k < n.length; ++k) if (isInNet(host, n[k][0], n[k][1])) return P;
  }}
  return "DIRECT";
}}
"#,
        domains = json!(domains),
        v6 = json!(v6),
        v4 = json!(v4)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_config_check() -> Result<()> {
        let Some(exe) = std::env::var_os("CHIMERA_TEST_SINGBOX") else {
            return Ok(());
        };
        let tmp = tempfile::tempdir()?;
        let ctx = Context::new(tmp.path().into());
        for mode in ["pac", "split", "tun"] {
            let cfg = Config {
                link: "socks5://192.0.2.1:1080".into(),
                mode: mode.into(),
                apps: vec!["browser".into()],
                tun_ipv6: true,
                ..Config::default()
            };
            write_rules(&ctx, &cfg)?;
            let config = ctx.data.join("test.json");
            write_json(&config, &build(&ctx, &cfg)?)?;
            let result = std::process::Command::new(&exe)
                .current_dir(tmp.path())
                .args(["check", "-c"])
                .arg(config)
                .output()?;
            ensure!(
                result.status.success(),
                "{}: {}",
                mode,
                String::from_utf8_lossy(&result.stderr)
            );
        }
        Ok(())
    }

    #[test]
    fn priority_and_dns_for_all_modes() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = Context::new(tmp.path().into());
        for mode in ["pac", "split", "tun"] {
            let cfg = Config {
                link: "socks5://example.invalid:1080".into(),
                mode: mode.into(),
                apps: vec!["browser.exe".into()],
                tun_ipv6: true,
                ..Config::default()
            };
            let c = build(&ctx, &cfg).unwrap();
            assert_eq!(c["outbounds"][0]["tag"], "proxy");
            assert_eq!(c["route"]["rule_set"].as_array().unwrap().len(), 4);
            let rules = c["route"]["rules"].as_array().unwrap();
            assert_eq!(
                rules[if mode == "pac" { 1 } else { 3 }]["rule_set"],
                json!(["chimera-direct-domains", "chimera-direct-ips"])
            );
            assert_eq!(c["dns"]["rules"][0]["server"], "dns-direct");
            assert_eq!(
                c["route"]["final"],
                if mode == "tun" { "proxy" } else { "direct" }
            );
            assert_eq!(
                c["dns"]["final"],
                if mode == "tun" {
                    "dns-proxy"
                } else {
                    "dns-direct"
                }
            );
            assert_eq!(
                rules
                    .iter()
                    .any(|r| r["process_name"] == json!(["browser.exe"])),
                mode == "split"
            );
            assert_eq!(
                c["inbounds"][0]["route_exclude_address"].is_array(),
                mode != "pac"
            );
            assert_eq!(
                rules
                    .iter()
                    .any(|r| r["rule_set"] == json!(["chimera-ips"])),
                mode != "tun"
            );
        }
    }
    #[test]
    fn rule_files_are_valid_even_without_lists() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = Context::new(tmp.path().into());
        std::fs::create_dir(ctx.root.join("lists")).unwrap();
        std::fs::write(
            ctx.root.join("lists/test.txt"),
            "example.com\n192.0.2.1/24\n",
        )
        .unwrap();
        let cfg = Config {
            lists: vec!["test".into()],
            direct_lists: Some(vec!["missing".into()]),
            ..Config::default()
        };
        write_rules(&ctx, &cfg).unwrap();
        let read = |name| crate::read_json(&rule_path(&ctx, name), Value::Null).unwrap();
        assert_eq!(
            read("domains")["rules"][0]["domain_suffix"][0],
            "example.com"
        );
        assert_eq!(read("ips")["rules"][0]["ip_cidr"][0], "192.0.2.0/24");
        assert_eq!(
            read("direct-domains")["rules"][0]["domain_suffix"][0],
            "chimera.invalid"
        );
    }
    #[test]
    fn pac_quotes_domains_and_limits_ipv6_to_hosts() {
        let pac = make_pac(
            &["double\"quote".into()],
            &[
                "203.0.113.1/24".into(),
                "2001:db8::1/128".into(),
                "2001:db8:1::/48".into(),
            ],
            7777,
        );
        assert!(pac.contains(r#"double\"quote"#));
        assert!(pac.contains("255.255.255.0"));
        assert!(pac.contains("2001:db8::1"));
        assert!(!pac.contains("2001:db8:1::"));
        assert!(pac.contains("127.0.0.1:7777"));
    }
}
