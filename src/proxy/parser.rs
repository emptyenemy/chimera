//! Share links and subscription lists. Keep transport credentials out of
//! descriptions, diagnostics, and errors (including HTTP client errors).

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::net::{Ipv6Addr, TcpStream, ToSocketAddrs};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use percent_encoding::percent_decode_str;
use regex::Regex;
use serde_json::{Value, json};
use url::Url;

pub const ENDPOINT_TYPES: &[&str] = &["wireguard", "tailscale"];
const UDP_TYPES: &[&str] = &["hysteria", "hysteria2", "tuic", "wireguard"];
const INVALID_PORT: &str = "err.proxy.parser.invalid_port";
const INVALID_JSON: &str = "err.proxy.parser.invalid_json";
const INVALID_SS: &str = "err.proxy.parser.ss_could_not_parse_host_port";
const INVALID_VM: &str = "err.proxy.parser.invalid_vmess_configuration";
const UNKNOWN_PROTOCOL: &str = "err.proxy.parser.protocol_is_not_supported_use_vless_trojan_ss_vm";
const MISSING_SCHEME: &str = "err.proxy.parser.this_does_not_look_like_a_link_missing_scheme";
const FETCH_ERROR: &str = "err.proxy.subscription.fetch";
const MAX_BYTES: usize = 2 << 20;
const MAX_SERVERS: usize = 200;

static SHARE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?i)(?:^|[^\w+.\-])((?:vless|trojan|ss|vmess|hysteria2?|hy2|tuic|anytls|socks(?:4a?|5h?)?|https?|naive\+(?:https|quic)|ssh|snell|wg|wireguard|tg)://[^\s"'<>]+)"#
).unwrap()
});

fn decode_b64(s: &str) -> Option<String> {
    let mut body: String = s
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            c => c,
        })
        .collect();
    while !body.len().is_multiple_of(4) {
        body.push('=');
    }
    String::from_utf8(STANDARD.decode(body).ok()?).ok()
}

fn unquote(s: &str) -> String {
    percent_decode_str(s).decode_utf8_lossy().into_owned()
}

fn decimal(s: &str) -> Option<u64> {
    let s = s.trim();
    if !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| decimal(v.as_str()?))
}

fn port(s: &str) -> Result<u16> {
    decimal(s)
        .and_then(|n| u16::try_from(n).ok())
        .filter(|n| *n > 0)
        .context(INVALID_PORT)
}

fn csv(s: &str) -> Vec<&str> {
    s.split(',').filter(|v| !v.is_empty()).collect()
}

fn put(out: &mut Value, field: &str, value: &str) {
    if !value.is_empty() {
        out[field] = json!(value);
    }
}

#[derive(Default)]
struct Query(HashMap<String, String>);

impl Query {
    fn parse(s: &str) -> Self {
        let mut q = Self::default();
        for (k, v) in url::form_urlencoded::parse(s.as_bytes()) {
            q.0.entry(k.into_owned()).or_insert_with(|| v.into_owned());
        }
        q
    }

    fn get(&self, key: &str) -> &str {
        self.0.get(key).map(String::as_str).unwrap_or_default()
    }

    fn first<'a>(&'a self, keys: &[&str], fallback: &'a str) -> &'a str {
        keys.iter()
            .map(|k| self.get(k))
            .find(|v| !v.is_empty())
            .unwrap_or(fallback)
    }

    fn yes(&self, keys: &[&str]) -> bool {
        keys.iter().any(|key| {
            matches!(
                self.get(key).to_ascii_lowercase().as_str(),
                "1" | "yes" | "true"
            )
        })
    }

    fn tls(&self, host: &str, default_alpn: &str) -> Value {
        let insecure = self.yes(&[
            "insecure",
            "allowInsecure",
            "allow_insecure",
            "skip-cert-verify",
        ]);
        self.tls_fields(host, default_alpn, insecure)
    }

    fn tls_fields(&self, host: &str, default_alpn: &str, insecure: bool) -> Value {
        let sni = self.first(&["sni", "peer"], host);
        let mut tls = json!({"enabled":true, "server_name":sni});
        if insecure {
            tls["insecure"] = json!(true);
        }
        let alpn = csv(self.first(&["alpn"], default_alpn));
        if !alpn.is_empty() {
            tls["alpn"] = json!(alpn);
        }
        if !self.get("fp").is_empty() {
            tls["utls"] = json!({"enabled":true,"fingerprint":self.get("fp")});
        }
        tls
    }

    fn transport(&self, ob: &mut Value, server: &str) -> Result<()> {
        let security = self.get("security").to_ascii_lowercase();
        let host = self.get("host");
        if !matches!(security.as_str(), "" | "none") {
            // VLESS and Trojan only support these two opt-outs. Do not silently
            // weaken certificate checks for previously ignored query fields.
            let insecure = ["allowInsecure", "insecure"]
                .iter()
                .any(|k| matches!(self.get(k), "1" | "true"));
            let mut tls =
                self.tls_fields(if host.is_empty() { server } else { host }, "", insecure);
            if security == "reality" {
                tls["reality"] = json!({"enabled":true, "public_key":self.get("pbk"), "short_id":self.get("sid")});
                tls["utls"] = json!({"enabled":true, "fingerprint":self.first(&["fp"],"chrome")});
            }
            ob["tls"] = tls;
        } else if ob["type"] == "trojan" {
            ob["tls"] = json!({"enabled":true, "server_name":self.first(&["sni"],server)});
        }

        let kind = self.first(&["type", "net"], "tcp").to_ascii_lowercase();
        let path = self.0.get("path").map(String::as_str).unwrap_or("/");
        ob["transport"] = match kind.as_str() {
            "tcp" | "raw" => return Ok(()),
            "ws" => {
                let mut ws = json!({"type":"ws","path":path});
                if !host.is_empty() {
                    ws["headers"] = json!({"Host":host});
                }
                ws
            }
            "grpc" => json!({"type":"grpc","service_name":self.first(&["serviceName","path"],"")}),
            "h2" | "http" => {
                let mut http = json!({"type":"http"});
                if !host.is_empty() {
                    http["host"] = json!(csv(host));
                }
                put(&mut http, "path", self.get("path"));
                http
            }
            "httpupgrade" => {
                let mut t = json!({"type":"httpupgrade","path":path});
                put(&mut t, "host", host);
                t
            }
            "quic" => json!({"type":"quic"}),
            _ => bail!("err.proxy.parser.unsupported_transport"),
        };
        Ok(())
    }
}

struct Endpoint {
    host: String,
    port: u16,
    user: String,
    password: String,
    hops: Vec<String>,
}

impl Endpoint {
    // Hysteria2 accepts a comma-separated port specification, not an ordinary URL port.
    fn parse(authority: &str, scheme: &str) -> Result<Self> {
        let (credentials, address) = authority.rsplit_once('@').unwrap_or(("", authority));
        let (user, password) = credentials.split_once(':').unwrap_or((credentials, ""));
        let missing = match scheme {
            "vless" => "err.proxy.parser.vless_missing_host_port",
            "trojan" => "err.proxy.parser.trojan_missing_host_port",
            "ss" => INVALID_SS,
            _ => "err.proxy.parser.missing_host",
        };
        let (host, spec) = if let Some(ip) = address.strip_prefix('[') {
            let (host, rest) = ip.split_once(']').context(missing)?;
            ensure!(host.parse::<Ipv6Addr>().is_ok(), missing);
            (
                host,
                if rest.is_empty() {
                    ""
                } else {
                    rest.strip_prefix(':').context(INVALID_PORT)?
                },
            )
        } else {
            address.split_once(':').unwrap_or((address, ""))
        };
        let mut host = unquote(host);
        ensure!(
            !host.is_empty()
                && !host.contains(['@', '/', '?', '#', '[', ']', '\\'])
                && !host.contains(char::is_whitespace)
                && !host.contains(char::is_control),
            missing
        );
        if matches!(scheme, "vless" | "trojan" | "ss") {
            host.make_ascii_lowercase();
        }
        let mut hops = Vec::new();
        let port = if spec.is_empty() {
            match scheme {
                "hysteria2" | "hy2" | "anytls" | "naive+https" | "naive+quic" | "https" => 443,
                "http" => 80,
                "ssh" => 22,
                "wireguard" | "wg" => 51820,
                s if s.starts_with("socks") => 1080,
                "vless" | "trojan" | "ss" => bail!(missing),
                _ => bail!(INVALID_PORT),
            }
        } else {
            for (i, item) in spec.split(',').enumerate() {
                if i > 0 || item.contains('-') {
                    ensure!(matches!(scheme, "hy2" | "hysteria2"), INVALID_PORT);
                    hops.push(port_range(item)?);
                }
            }
            port(spec.split([',', '-']).next().unwrap_or_default())?
        };
        Ok(Self {
            host,
            port,
            user: unquote(user),
            password: unquote(password),
            hops,
        })
    }

    fn auth(&self) -> String {
        if self.password.is_empty() {
            self.user.clone()
        } else {
            format!("{}:{}", self.user, self.password)
        }
    }
}

fn port_range(spec: &str) -> Result<String> {
    let (a, b) = spec.split_once(['-', ':']).unwrap_or((spec, spec));
    let (a, b) = (port(a)?, port(b)?);
    ensure!(a <= b, INVALID_PORT);
    Ok(format!("{a}:{b}"))
}

fn shadowsocks(body: &str, q: &Query) -> Result<Value> {
    let (auth, server) = if let Some((auth, server)) = body.rsplit_once('@') {
        (
            decode_b64(&unquote(auth)).context(INVALID_SS)?,
            server.trim_end_matches('/').to_owned(),
        )
    } else {
        let decoded = decode_b64(body).context(INVALID_SS)?;
        let (auth, server) = decoded.rsplit_once('@').context(INVALID_SS)?;
        (auth.to_owned(), server.to_owned())
    };
    let (method, password) = auth.split_once(':').context(INVALID_SS)?;
    ensure!(!method.is_empty(), INVALID_SS);
    let ep = Endpoint::parse(&server, "ss")?;
    let mut ob = json!({"type":"shadowsocks","server":ep.host,"server_port":ep.port,"method":method,"password":password});
    let plugin = q.get("plugin");
    let (name, options) = plugin.split_once(';').unwrap_or((plugin, ""));
    if !name.is_empty() {
        let name = match name {
            "simple-obfs" => "obfs-local",
            "obfs-local" | "v2ray-plugin" => name,
            _ => bail!("err.proxy.parser.unsupported_ss_plugin"),
        };
        put(&mut ob, "plugin", name);
        put(&mut ob, "plugin_opts", options);
    }
    Ok(ob)
}

fn vmess(body: &str) -> Result<(Value, String)> {
    let cfg: Value = serde_json::from_str(&decode_b64(body).context(INVALID_VM)?)
        .ok()
        .context(INVALID_VM)?;
    ensure!(cfg.is_object(), INVALID_VM);
    for key in ["add", "id", "net", "path", "host", "tls", "sni", "ps"] {
        ensure!(cfg.get(key).is_none_or(Value::is_string), INVALID_VM);
    }
    let field = |key: &str| cfg[key].as_str().unwrap_or_default();
    let host = field("add");
    ensure!(
        !host.is_empty() && !cfg["port"].is_null(),
        "err.proxy.parser.vmess_missing_add_port"
    );
    let port = number(&cfg["port"])
        .filter(|p| (1..=65535).contains(p))
        .context(INVALID_PORT)?;
    let aid = match &cfg["aid"] {
        v if v.is_null() || v == "" => 0,
        v => number(v).context(INVALID_VM)?,
    };
    let mut ob = json!({"type":"vmess","server":host,"server_port":port,"uuid":field("id"),"alter_id":aid,"security":"auto"});
    let mut q = Query::default();
    for key in ["net", "path", "host", "sni"] {
        q.0.insert(key.to_owned(), field(key).to_owned());
    }
    if matches!(
        field("tls").to_ascii_lowercase().as_str(),
        "tls" | "reality"
    ) {
        q.0.insert("security".into(), field("tls").to_owned());
    }
    q.transport(&mut ob, host)?;
    Ok((ob, field("ps").trim().to_owned()))
}

fn mbps(s: &str) -> Result<u64> {
    let text = s.to_ascii_lowercase();
    decimal(text.trim().trim_end_matches("mbps"))
        .filter(|n| *n > 0)
        .context("err.proxy.parser.invalid_bandwidth")
}

fn wireguard(ep: &Endpoint, q: &Query) -> Result<Value> {
    let private = if ep.user.is_empty() {
        q.first(&["privatekey", "privateKey", "secretKey", "pk"], "")
    } else {
        &ep.user
    };
    let public = q.first(
        &["publickey", "publicKey", "peer_pk", "peer_public_key"],
        "",
    );
    ensure!(
        !private.is_empty() && !public.is_empty(),
        "err.proxy.parser.wireguard_missing_keys"
    );
    let addresses: Vec<_> = csv(q.first(&["address", "ip", "local_address"], ""))
        .into_iter()
        .map(|s| {
            if s.contains('/') {
                s.to_owned()
            } else if s.contains(':') {
                format!("{s}/128")
            } else {
                format!("{s}/32")
            }
        })
        .collect();
    ensure!(
        !addresses.is_empty(),
        "err.proxy.parser.wireguard_missing_address"
    );
    let mut peer = json!({"address":ep.host,"port":ep.port,"public_key":public,"allowed_ips":["0.0.0.0/0","::/0"]});
    put(
        &mut peer,
        "pre_shared_key",
        q.first(
            &["presharedkey", "preSharedKey", "pre_shared_key", "psk"],
            "",
        ),
    );
    if !q.get("reserved").is_empty() {
        let bytes = q
            .get("reserved")
            .split(',')
            .map(|s| u8::try_from(decimal(s)?).ok())
            .collect::<Option<Vec<_>>>()
            .filter(|v| v.len() == 3)
            .context("err.proxy.parser.wireguard_invalid_reserved")?;
        peer["reserved"] = json!(bytes);
    }
    let mut ob =
        json!({"type":"wireguard","address":addresses,"private_key":private,"peers":[peer]});
    if !q.get("mtu").is_empty() {
        ob["mtu"] = json!(
            decimal(q.get("mtu"))
                .filter(|n| (576..=9000).contains(n))
                .context("err.proxy.parser.wireguard_invalid_mtu")?
        );
    }
    Ok(ob)
}

fn telegram(kind: &str, q: &Query) -> Result<Value> {
    ensure!(
        !kind.eq_ignore_ascii_case("proxy"),
        "err.proxy.parser.mtproto_link"
    );
    ensure!(kind.eq_ignore_ascii_case("socks"), UNKNOWN_PROTOCOL);
    let host = q.get("server");
    ensure!(!host.is_empty(), "err.proxy.parser.missing_host");
    let mut ob = json!({"type":"socks","server":host,"server_port":port(q.first(&["port"],"1080"))?,"version":"5"});
    put(&mut ob, "username", q.get("user"));
    put(&mut ob, "password", q.get("pass"));
    Ok(ob)
}

fn outbound(scheme: &str, body: &str, q: &Query) -> Result<Value> {
    let (authority, path) = body.split_once('/').unwrap_or((body, ""));
    match scheme {
        "ss" => return shadowsocks(body, q),
        "tg" => return telegram(authority, q),
        _ => {}
    }
    let ep = Endpoint::parse(authority, scheme)?;
    let host = &ep.host;
    let mut ob = json!({"type":scheme,"server":host,"server_port":ep.port});
    match scheme {
        "vless" | "trojan" => {
            if scheme == "vless" {
                ob["uuid"] = json!(ep.user);
                put(&mut ob, "flow", q.get("flow"));
            } else {
                ob["password"] = json!(ep.user);
            }
            q.transport(&mut ob, host)?;
        }
        "hy2" | "hysteria2" => {
            ob["type"] = json!("hysteria2");
            ob["password"] = json!(q.first(&["auth"], &ep.auth()));
            ob["tls"] = q.tls(host, "");
            if !ep.hops.is_empty() {
                ob["server_ports"] = json!(ep.hops);
            } else if !q.get("mport").is_empty() {
                let ports = csv(q.get("mport"))
                    .into_iter()
                    .map(port_range)
                    .collect::<Result<Vec<_>>>()?;
                ob["server_ports"] = json!(ports);
            }
            match q.get("obfs").to_ascii_lowercase().as_str() {
                "salamander" => {
                    ob["obfs"] = json!({"type":"salamander","password":q.get("obfs-password")})
                }
                "" | "none" => (),
                _ => bail!("err.proxy.parser.unsupported_obfs"),
            }
            for (key, field) in [("upmbps", "up_mbps"), ("downmbps", "down_mbps")] {
                if !q.get(key).is_empty() {
                    ob[field] = json!(mbps(q.get(key))?);
                }
            }
        }
        "hysteria" => {
            ensure!(
                q.first(&["protocol"], "udp").eq_ignore_ascii_case("udp"),
                "err.proxy.parser.unsupported_hysteria_protocol"
            );
            ob["tls"] = q.tls(host, "hysteria");
            ob["up_mbps"] = json!(mbps(q.first(&["upmbps", "up"], "10"))?);
            ob["down_mbps"] = json!(mbps(q.first(&["downmbps", "down"], "50"))?);
            put(&mut ob, "auth_str", q.get("auth"));
            put(
                &mut ob,
                "obfs",
                q.first(&["obfsParam", "obfs-password"], ""),
            );
        }
        "tuic" => {
            ensure!(!ep.user.is_empty(), "err.proxy.parser.missing_credentials");
            ob["uuid"] = json!(ep.user);
            ob["password"] = json!(ep.password);
            ob["tls"] = q.tls(host, "h3");
            put(
                &mut ob,
                "congestion_control",
                q.first(&["congestion_control", "congestion-control"], ""),
            );
            let mode = q.first(&["udp_relay_mode", "udp-relay-mode"], "");
            ensure!(
                matches!(mode, "" | "native" | "quic"),
                "err.proxy.parser.invalid_tuic_relay_mode"
            );
            put(&mut ob, "udp_relay_mode", mode);
            if q.yes(&["reduce_rtt", "zero_rtt_handshake"]) {
                ob["zero_rtt_handshake"] = json!(true);
            }
        }
        "anytls" => {
            ensure!(!ep.user.is_empty(), "err.proxy.parser.missing_credentials");
            ob["password"] = json!(ep.auth());
            ob["tls"] = q.tls(host, "");
        }
        "ssh" => {
            ob["user"] = json!(if ep.user.is_empty() { "root" } else { &ep.user });
            put(&mut ob, "password", &ep.password);
        }
        "snell" => {
            let psk = if ep.user.is_empty() {
                q.get("psk")
            } else {
                &ep.user
            };
            ensure!(!psk.is_empty(), "err.proxy.parser.missing_credentials");
            ob["psk"] = json!(psk);
            ob["version"] = json!(
                decimal(q.first(&["version"], "4"))
                    .filter(|v| (1..=4).contains(v))
                    .context("err.proxy.parser.invalid_snell_version")?
            );
            if !matches!(q.get("obfs"), "" | "none") {
                put(&mut ob, "obfs_mode", q.get("obfs"));
                put(&mut ob, "obfs_host", q.get("obfs-host"));
            }
        }
        "wireguard" | "wg" => return wireguard(&ep, q),
        "socks" | "socks4" | "socks4a" | "socks5" | "socks5h" | "naive+https" | "naive+quic"
        | "http" | "https" => {
            if scheme.starts_with("socks") {
                let version = match scheme {
                    "socks4" => "4",
                    "socks4a" => "4a",
                    _ => "5",
                };
                ensure!(
                    version == "5" || ep.password.is_empty(),
                    "err.proxy.parser.socks4_no_password"
                );
                ob["type"] = json!("socks");
                ob["version"] = json!(version);
            } else if scheme.starts_with("naive+") {
                ob["type"] = json!("naive");
                if scheme == "naive+quic" {
                    ob["quic"] = json!(true);
                }
                ob["tls"] = q.tls(host, "");
            } else {
                if telegram_host(host) {
                    return telegram(path.trim_matches('/'), q);
                }
                ensure!(
                    path.trim_matches('/').is_empty() && q.0.is_empty(),
                    "err.proxy.parser.looks_like_subscription"
                );
                ob["type"] = json!("http");
                if scheme == "https" {
                    ob["tls"] = q.tls(host, "");
                }
            }
            put(&mut ob, "username", &ep.user);
            put(&mut ob, "password", &ep.password);
        }
        _ => bail!(UNKNOWN_PROTOCOL),
    }
    Ok(ob)
}

fn supported(ob: &Value) -> bool {
    let kind = ob["type"].as_str().unwrap_or_default();
    ENDPOINT_TYPES.contains(&kind)
        || matches!(
            kind,
            "socks"
                | "http"
                | "shadowsocks"
                | "vmess"
                | "trojan"
                | "naive"
                | "hysteria"
                | "vless"
                | "shadowtls"
                | "tuic"
                | "hysteria2"
                | "anytls"
                | "tor"
                | "ssh"
                | "snell"
        )
}

fn json_items(data: Value) -> Result<Vec<Value>> {
    match data {
        Value::Array(items) => Ok(items),
        Value::Object(mut object)
            if object.contains_key("endpoints") || object.contains_key("outbounds") =>
        {
            let mut items = Vec::new();
            for key in ["endpoints", "outbounds"] {
                match object.remove(key) {
                    Some(Value::Array(entries)) => items.extend(entries),
                    None | Some(Value::Null) => (),
                    _ => bail!(INVALID_JSON),
                }
            }
            Ok(items)
        }
        Value::Object(_) => Ok(vec![data]),
        _ => bail!(INVALID_JSON),
    }
}

// A downloaded profile must be self-contained. In particular it must never
// select a local program or read a private key from disk. A transport's plain
// "path" (the path part of a URL) is valid.
fn self_contained(v: &Value) -> bool {
    match v {
        Value::Array(values) => values.iter().all(self_contained),
        Value::Object(map) => map.iter().all(|(key, value)| {
            if key.ends_with("_path")
                || key.ends_with("_directory")
                || matches!(
                    key.as_str(),
                    "executable" | "extra_args" | "data_dir" | "state_dir"
                )
            {
                return false;
            }
            if key == "plugin" {
                return matches!(value.as_str(), Some("obfs-local" | "v2ray-plugin" | ""));
            }
            self_contained(value)
        }),
        _ => true,
    }
}

// Read the references once, so both a pasted config and a subscription
// select only root outbounds and preserve their ordered detours.
struct Profiles<'a> {
    items: &'a [Value],
    by_tag: HashMap<&'a str, &'a Value>,
    detours: HashSet<&'a str>,
}

impl<'a> Profiles<'a> {
    fn new(items: &'a [Value]) -> Result<Self> {
        let mut by_tag = HashMap::new();
        let mut detours = HashSet::new();
        for item in items {
            ensure!(item.is_object(), INVALID_JSON);
            if let Some(tag) = item.get("tag") {
                let tag = tag.as_str().context(INVALID_JSON)?;
                ensure!(
                    tag.is_empty() || by_tag.insert(tag, item).is_none(),
                    INVALID_JSON
                );
            }
            if let Some(dest) = item.get("detour") {
                detours.insert(dest.as_str().context(INVALID_JSON)?);
            }
        }
        Ok(Self {
            items,
            by_tag,
            detours,
        })
    }

    fn roots(&self) -> impl Iterator<Item = &'a Value> {
        self.items.iter().filter(|item| {
            supported(item)
                && item["tag"]
                    .as_str()
                    .is_none_or(|t| !self.detours.contains(t))
        })
    }

    fn chain(&self, main: &'a Value) -> Result<Vec<&'a Value>> {
        ensure!(self_contained(main), INVALID_JSON);
        let mut chain = Vec::new();
        let mut next = main;
        let mut seen = HashSet::new();
        while let Some(dest) = next["detour"].as_str().filter(|s| !s.is_empty()) {
            ensure!(seen.insert(dest), INVALID_JSON);
            next = self.by_tag.get(dest).context(INVALID_JSON)?;
            ensure!(
                (supported(next) || next["type"] == "direct") && self_contained(next),
                INVALID_JSON
            );
            chain.push(next);
        }
        Ok(chain)
    }
}

fn from_json(s: &str) -> Result<(Value, Vec<Value>, String)> {
    let items = json_items(serde_json::from_str(s).ok().context(INVALID_JSON)?)?;
    let profiles = Profiles::new(&items)?;
    let main = profiles
        .roots()
        .next()
        .context("err.proxy.parser.unsupported_json_type")?;
    let chain = profiles.chain(main)?.into_iter().cloned().collect();
    let mut ob = main.clone();
    let label = ob
        .as_object_mut()
        .context(INVALID_JSON)?
        .remove("tag")
        .and_then(|v| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned))
        .unwrap_or_else(|| ob["type"].as_str().unwrap_or_default().to_owned());
    Ok((ob, chain, label))
}

fn json_links(s: &str) -> Result<Vec<String>> {
    let mut items = json_items(serde_json::from_str(s).ok().context(INVALID_JSON)?)?;
    items.retain(|v| supported(v) || v["type"] == "direct");
    let profiles = Profiles::new(&items)?;
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    let mut budget = MAX_BYTES;
    for main in profiles.roots() {
        let Ok(mut chain) = profiles.chain(main) else {
            continue;
        };
        let text = if chain.is_empty() {
            main.to_string()
        } else {
            chain.insert(0, main);
            serde_json::to_string(&chain)?
        };
        // A shared detour may be copied into multiple profiles. Keep total
        // memory bounded even for a graph with many users of a large object.
        let Some(left) = budget.checked_sub(text.len()) else {
            break;
        };
        if seen.insert(text.clone()) {
            result.push(text);
            budget = left;
            if result.len() >= MAX_SERVERS {
                break;
            }
        }
    }
    Ok(result)
}

fn server_address(ob: &Value) -> Option<(&str, u16)> {
    let peer = &ob["peers"][0];
    let (host, port) = if ob["server"].is_string() && !ob["server_port"].is_null() {
        (ob["server"].as_str()?, number(&ob["server_port"])?)
    } else {
        (peer["address"].as_str()?, number(&peer["port"])?)
    };
    (!host.is_empty() && port > 0).then_some((host, u16::try_from(port).ok()?))
}

fn server_description(ob: &Value) -> String {
    if let Some((host, port)) = server_address(ob) {
        if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        }
    } else {
        ob["server"].as_str().unwrap_or("—").to_owned()
    }
}

fn decode_paste(s: &str) -> Option<String> {
    if s.starts_with(['[', '{']) || s.contains("://") {
        return None;
    }
    decode_b64(s)
}

/// The complete result contains private data; use summary() for display.
pub fn parse_link(raw: &str) -> Result<Value> {
    let decoded = decode_paste(raw.trim());
    let text = decoded.as_deref().unwrap_or(raw).trim();
    let (ob, chain, name) = if text.starts_with(['[', '{']) {
        from_json(text)?
    } else {
        let link =
            SHARE
                .captures(text)
                .and_then(|c| c.get(1))
                .context(if text.contains("://") {
                    UNKNOWN_PROTOCOL
                } else {
                    MISSING_SCHEME
                })?;
        // A single pasted link may contain a wrapped base64 payload or a label with spaces.
        let text = if link.start() == 0 && text.matches("://").count() == 1 {
            text
        } else {
            link.as_str()
        };
        let (scheme, rest) = text.split_once("://").context(MISSING_SCHEME)?;
        let scheme = scheme.to_ascii_lowercase();
        let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
        let (body, query) = rest.split_once('?').unwrap_or((rest, ""));
        let (ob, name) = if scheme == "vmess" {
            vmess(body)?
        } else {
            (
                outbound(&scheme, body, &Query::parse(query))?,
                String::new(),
            )
        };
        (
            ob,
            Vec::new(),
            if fragment.is_empty() {
                name
            } else {
                unquote(fragment)
            },
        )
    };
    // These are also displayed by non-secret CLI output. Treat the provider's
    // profile name and server field as untrusted display text.
    let safe = |s: &str| !s.is_empty() && !s.contains("://") && !s.contains(char::is_control);
    let server = server_description(&ob);
    let server = if safe(&server) && !server.contains('@') {
        server.as_str()
    } else {
        "—"
    };
    let label = if safe(&name) { name.as_str() } else { server };
    let security = if ob["tls"]["reality"]["enabled"] == true {
        "reality"
    } else if ob["tls"]["enabled"] == true {
        "tls"
    } else {
        "none"
    };
    Ok(
        json!({"protocol":ob["type"],"security":security,"label":label,"server":server,"outbound":ob,"chain":chain}),
    )
}

fn telegram_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("t.me") || host.eq_ignore_ascii_case("telegram.me")
}

pub fn is_subscription_url(raw: &str) -> bool {
    let s = raw.trim();
    if s.contains(['\n', '\r']) || !s.contains("://") {
        return false;
    }
    Url::parse(s).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some_and(|h| !telegram_host(h))
            && (!url.path().trim_matches('/').is_empty()
                || url.query().is_some_and(|q| !q.is_empty()))
    })
}

fn read_body(reader: impl Read) -> Result<String> {
    let mut bytes = Vec::new();
    reader
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()
        .context(FETCH_ERROR)?;
    ensure!(bytes.len() <= MAX_BYTES, "err.proxy.subscription.too_big");
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn fetch(url: &str) -> Result<String> {
    ensure!(is_subscription_url(url), FETCH_ERROR);
    // Drop reqwest's URL-bearing errors and never send a token as Referer on a redirect.
    let response = reqwest::blocking::Client::builder()
        .user_agent("v2rayN/7.0 (Chimera)")
        .referer(false)
        .timeout(Duration::from_secs(20))
        .build()
        .and_then(|client| client.get(url.trim()).send())
        .and_then(|r| r.error_for_status())
        .ok()
        .context(FETCH_ERROR)?;
    read_body(response)
}

pub fn links(raw: &str) -> Vec<String> {
    let decoded = decode_paste(raw.trim());
    let s = decoded.as_deref().unwrap_or(raw).trim();
    if s.starts_with(['{', '[']) {
        json_links(s).unwrap_or_default()
    } else {
        let mut seen = HashSet::new();
        s.lines()
            .map(str::trim)
            .filter(|line| {
                line.contains("://")
                    && !seen.contains(line)
                    && parse_link(line).is_ok()
                    && seen.insert(*line)
            })
            .take(MAX_SERVERS)
            .map(str::to_owned)
            .collect()
    }
}

pub fn summary(link: &str) -> Result<Value> {
    let parsed = parse_link(link)?;
    Ok(json!({"label":parsed["label"],"server":parsed["server"],"protocol":parsed["protocol"]}))
}

pub fn is_udp(link: &str) -> bool {
    parse_link(link).is_ok_and(|p| UDP_TYPES.contains(&p["protocol"].as_str().unwrap_or_default()))
}

fn ping_with(link: &str, connect: impl FnOnce(&str, u16) -> Option<Duration>) -> Option<u64> {
    let parsed = parse_link(link).ok()?;
    if UDP_TYPES.contains(&parsed["protocol"].as_str()?) {
        return None;
    }
    let (host, port) = server_address(&parsed["outbound"])?;
    Some((connect(host, port)?.as_secs_f64() * 1000.).round() as u64)
}

pub fn ping(link: &str) -> Option<u64> {
    ping_with(link, |host, port| {
        let started = Instant::now();
        for address in (host, port).to_socket_addrs().ok()? {
            let timeout = Duration::from_secs(3).checked_sub(started.elapsed())?;
            if TcpStream::connect_timeout(&address, timeout).is_ok() {
                return Some(started.elapsed());
            }
        }
        None
    })
}

pub fn ping_all(servers: &[String]) -> Vec<Option<u64>> {
    let mut results = vec![None; servers.len()];
    let batch = servers.len().div_ceil(32).max(1);
    std::thread::scope(|scope| {
        for (chunk, out) in servers.chunks(batch).zip(results.chunks_mut(batch)) {
            scope.spawn(move || {
                for (link, slot) in chunk.iter().zip(out) {
                    *slot = ping(link);
                }
            });
        }
    });
    results
}

pub fn choose(servers: &[String], pings: &[Option<u64>]) -> usize {
    pings
        .iter()
        .take(servers.len())
        .enumerate()
        .filter_map(|(i, v)| v.map(|ms| (ms, i)))
        .min()
        .map(|(_, i)| i)
        .or_else(|| servers.iter().position(|link| is_udp(link)))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    fn parsed(s: &str) -> Value {
        parse_link(s).expect("valid test profile")
    }
    fn ob(s: &str) -> Value {
        parsed(s)["outbound"].take()
    }

    #[test]
    fn vless_tls_and_reality() {
        let v = parsed("vless://uuid@[2001:db8::1]:8443?security=none#My%20Server%20%231");
        assert_eq!(
            v,
            json!({"outbound":{"type":"vless","uuid":"uuid","server":"2001:db8::1","server_port":8443},
           "chain":[],"protocol":"vless","security":"none","server":"[2001:db8::1]:8443","label":"My Server #1"})
        );
        let v = parsed(
            "vless://uuid@h.example:443?security=reality&sni=cdn.example&pbk=pk&sid=s&flow=vision",
        );
        assert_eq!(v["security"], "reality");
        assert_eq!(v["outbound"]["flow"], "vision");
        assert_eq!(
            v["outbound"]["tls"],
            json!({"enabled":true,"server_name":"cdn.example",
            "reality":{"enabled":true,"public_key":"pk","short_id":"s"},"utls":{"enabled":true,"fingerprint":"chrome"}})
        );
        assert_eq!(
            ob("trojan://p%40ss%3Aword@h.example:443"),
            json!({"type":"trojan","server":"h.example",
            "server_port":443,"password":"p@ss:word","tls":{"enabled":true,"server_name":"h.example"}})
        );
    }

    #[test]
    fn transport_paths_decoded_once_and_first_query_wins() {
        for kind in ["ws", "http", "h2", "httpupgrade"] {
            let v = ob(&format!(
                "vless://id@x:443?type={kind}&type=kcp&host=cdn&path=%2Fa%252Fb"
            ));
            assert_eq!(v["transport"]["path"], "/a%2Fb");
        }
        let v = ob("vless://id@x:443?type=h2&host=a,b");
        assert_eq!(v["transport"], json!({"type":"http","host":["a","b"]}));
        assert_eq!(
            ob("trojan://p@h:443?type=grpc&serviceName=test")["transport"]["service_name"],
            "test"
        );
        assert_eq!(
            ob("vless://u@h:443?type=quic")["transport"],
            json!({"type":"quic"})
        );
        for kind in ["kcp", "xhttp", "splithttp"] {
            assert!(parse_link(&format!("vless://id@h:443?type={kind}")).is_err());
        }
    }

    #[test]
    fn shadowsocks_both_encodings_and_plugins() {
        let encoded = URL_SAFE_NO_PAD.encode("aes-256-gcm:пароль@x:y@[2001:db8::1]:8388");
        let v = parsed(&format!("ss://{encoded}#legacy"));
        assert_eq!(v["server"], "[2001:db8::1]:8388");
        assert_eq!(v["outbound"]["password"], "пароль@x:y");
        let auth = STANDARD.encode("aes-256-gcm:pass").replace('=', "%3D");
        let v = ob(&format!(
            "ss://{auth}@test.example:8388/?plugin=simple-obfs%3Bobfs%3Dhttp"
        ));
        assert_eq!(
            v,
            json!({"type":"shadowsocks","server":"test.example","server_port":8388,
           "password":"pass","method":"aes-256-gcm","plugin":"obfs-local","plugin_opts":"obfs=http"})
        );
        assert!(parse_link(&format!("ss://{auth}@x:80?plugin=unknown")).is_err());
        assert!(parse_link(&format!("ss://{auth}!@x:80")).is_err());
    }

    fn vm(cfg: Value) -> String {
        let b = STANDARD.encode(cfg.to_string());
        format!("vmess://{}\n{}", &b[..4], &b[4..])
    }

    #[test]
    fn vmess_json_round_trip_and_invalid_types() {
        let v = parsed(&vm(
            json!({"add":"x","port":"443","id":"u","net":"ws","host":"cdn","path":"/a%2Fb",
            "aid":"0","tls":"tls","ps":"  title  "}),
        ));
        assert_eq!(v["label"], "title");
        assert_eq!(
            v["outbound"]["transport"],
            json!({"type":"ws","headers":{"Host":"cdn"},"path":"/a%2Fb"})
        );
        assert_eq!(v["outbound"]["tls"]["server_name"], "cdn");
        for port in [
            json!(0),
            json!(-1),
            json!(65536),
            json!(true),
            json!(0.5),
            json!("4.0"),
            json!([]),
        ] {
            assert!(parse_link(&vm(json!({"add":"x","port":port}))).is_err());
        }
        for cfg in [
            json!({"add":"x","port":"443","aid":-1}),
            json!({"add":"x","port":44,"net":[]}),
            json!(true),
        ] {
            assert!(parse_link(&vm(cfg)).is_err());
        }
        assert_eq!(
            ob(&vm(json!({"add":"x","port":65535})))["server_port"],
            65535
        );
    }

    #[test]
    fn udp_versions_and_ports() {
        let v =
            ob("hy2://u:p@x:443,2000-2500,3000/?obfs=salamander&obfs-password=z&upmbps=10+Mbps");
        assert_eq!(
            v,
            json!({"type":"hysteria2","server":"x","password":"u:p","server_port":443,
          "server_ports":["2000:2500","3000:3000"],"tls":{"enabled":true,"server_name":"x"},
          "obfs":{"type":"salamander","password":"z"},"up_mbps":10})
        );
        assert_eq!(
            ob("hysteria2://p@x?mport=400-800")["server_ports"],
            json!(["400:800"])
        );
        let v = ob("hysteria://x:123?auth=abc&peer=z&obfsParam=test");
        assert_eq!(
            v,
            json!({"type":"hysteria","server":"x","server_port":123,"auth_str":"abc","obfs":"test",
            "up_mbps":10,"down_mbps":50,"tls":{"enabled":true,"server_name":"z","alpn":["hysteria"]}})
        );
        let v = ob(
            "tuic://id:p@x:443?congestion-control=bbr&udp_relay_mode=quic&allow_insecure=1&reduce_rtt=yes",
        );
        assert_eq!(
            v["tls"],
            json!({"enabled":true,"server_name":"x","alpn":["h3"],"insecure":true})
        );
        assert_eq!(v["congestion_control"], "bbr");
        assert_eq!(v["udp_relay_mode"], "quic");
        assert_eq!(v["zero_rtt_handshake"], true);
        assert_eq!(ob("anytls://u@x")["server_port"], 443);
    }

    #[test]
    fn socks_http_telegram_and_other_formats() {
        for (scheme, version) in [
            ("socks", "5"),
            ("socks5h", "5"),
            ("socks5", "5"),
            ("socks4a", "4a"),
            ("socks4", "4"),
        ] {
            assert_eq!(
                ob(&format!("{scheme}://x")),
                json!({"type":"socks","server":"x","server_port":1080,"version":version})
            );
        }
        let expected = json!({"type":"socks","server":"x","server_port":1080,"version":"5","username":"u@","password":"p:"});
        for s in [
            "socks5://u%40:p%3A@x",
            "https://t.me/socks?server=x&user=u%40&pass=p%3A",
            "tg://socks?server=x&user=u%40&pass=p%3A",
        ] {
            assert_eq!(ob(s), expected);
        }
        assert_eq!(ob("http://x")["server_port"], 80);
        assert_eq!(parsed("https://x")["security"], "tls");
        assert_eq!(ob("ssh://x")["user"], "root");
        assert_eq!(ob("naive+quic://u:p@x")["quic"], true);
        assert_eq!(ob("naive+https://u:p@x")["username"], "u");
        assert_eq!(
            ob("snell://k@x:123?version=3&obfs=tls&obfs-host=cdn")["obfs_host"],
            "cdn"
        );
    }

    #[test]
    fn wireguard_fields_and_aliases() {
        let v = ob(
            "wireguard://x%3D@host?publicKey=y&address=10.0.0.1,fd00::2&reserved=1,2,3&mtu=1280&psk=z",
        );
        assert_eq!(
            v,
            json!({"type":"wireguard","private_key":"x=","address":["10.0.0.1/32","fd00::2/128"],"mtu":1280,
            "peers":[{"address":"host","port":51820,"public_key":"y","pre_shared_key":"z","reserved":[1,2,3],
                "allowed_ips":["0.0.0.0/0","::/0"]}]})
        );
        assert_eq!(
            parsed("wg://host:2408?pk=a&peer_pk=b&local_address=10.0.0.1/32")["server"],
            "host:2408"
        );
    }

    #[test]
    fn invalid_links_fail_without_echoing_credentials() {
        for bad in [
            "",
            "broken",
            "bad://private@x",
            "ss://!",
            "vmess://junk",
            "trojan://private@:443",
            "vless://private@x",
            "socks://x:65536",
            "socks4://u:private@x",
            "tuic://x:443",
            "tuic://u:p@x",
            "tuic://u:p@x:443?udp_relay_mode=bad",
            "hy2://u@x:2-1",
            "hy2://u@x:0",
            "hy2://u@x?obfs=bad",
            "hysteria://x:1?protocol=tcp",
            "hysteria://x:1?upmbps=fast",
            "anytls://x",
            "snell://k@x:1?version=10",
            "wg://x?pk=p",
            "wg://x?pk=a&peer_pk=b",
            "wg://x?pk=a&peer_pk=b&ip=10.0.0.1&reserved=128,256,1",
            "wg://x?pk=a&peer_pk=b&ip=10.0.0.1&mtu=9999",
            "tg://proxy?secret=private",
            "https://sub.example/s/private",
        ] {
            assert!(!format!("{:#}", parse_link(bad).unwrap_err()).contains("private"));
        }
    }

    #[test]
    fn json_outbound_endpoint_and_detour_graph() {
        let cfg = json!({"outbounds":[{"type":"direct","tag":"direct"},
            {"type":"shadowsocks","tag":"main","detour":"mid"},{"type":"shadowtls","tag":"mid","detour":"end"}],
            "endpoints":[{"type":"wireguard","tag":"end"}]});
        let p = parsed(&cfg.to_string());
        assert_eq!(p["label"], "main");
        assert!(p["outbound"].get("tag").is_none());
        assert_eq!(p["chain"][0]["tag"], "mid");
        assert_eq!(p["chain"][1]["tag"], "end");
        assert_eq!(parsed(r#"{"type":"tor"}"#)["protocol"], "tor");
        for bad in [
            r#"{"type":"direct"}"#,
            r#"{"type":"vless","detour":"gone"}"#,
            r#"[{"type":"vless","detour":"x"},{"type":"ssh","tag":"x","detour":"x"}]"#,
            r#"{"type":"tor","executable_path":"/tmp/unknown"}"#,
            r#"{"type":"ssh","private_key_path":"local"}"#,
        ] {
            assert!(parse_link(bad).is_err());
        }
        let profiles = links(&cfg.to_string());
        assert_eq!(profiles.len(), 1);
        assert_eq!(parsed(&profiles[0]), p);
    }

    #[test]
    fn tls_verification_not_disabled_by_unrelated_options() {
        let v = ob("vless://u@x:443?security=tls&skip-cert-verify=1&allowInsecure=yes");
        assert!(v["tls"].get("insecure").is_none());
        let v = ob("vless://u@x:443?security=tls&allowInsecure=1");
        assert_eq!(v["tls"]["insecure"], true);
    }

    #[test]
    fn untrusted_descriptions_cannot_echo_urls_or_control_characters() {
        for s in [
            "trojan://a@h:443#https%3A%2F%2Fsub.example%2Fprivate",
            "socks://h#%1B%5B31mprivate",
            r#"{"type":"socks","server":"https://sub.example/private","server_port":80}"#,
        ] {
            assert!(!summary(s).unwrap().to_string().contains("private"));
        }
    }

    #[test]
    fn unsupported_subscription_items_are_ignored() {
        let entries = links(
            r#"{"outbounds":[123,{"type":"direct"},{"type":"http","server":"h","server_port":80}]}"#,
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(parsed(&entries[0])["server"], "h:80");
    }

    #[test]
    fn subscription_detection_and_boundaries() {
        assert!(is_subscription_url("https://provider.example/api"));
        assert!(is_subscription_url("https://provider.example/?token=test"));
        for s in [
            "https://proxy.example/",
            "https://t.me/socks?server=x",
            "http://x/a\nhttp://x/b",
            "n/a",
        ] {
            assert!(!is_subscription_url(s));
        }
        assert_eq!(
            read_body(std::io::repeat(0)).unwrap_err().to_string(),
            "err.proxy.subscription.too_big"
        );
        assert_eq!(
            read_body(std::io::repeat(0).take(MAX_BYTES as u64))
                .unwrap()
                .len(),
            MAX_BYTES
        );
        let input = (0..220)
            .map(|p| format!("socks://host:{p}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(links(&input).len(), MAX_SERVERS);
    }

    #[test]
    fn pasted_text_base64_and_summary() {
        let first = "trojan://private@a.example:443#First";
        let last = "hy2://private@b.example:443#Last";
        assert_eq!(parsed(&format!("Сервер\n{first}\nготов"))["label"], "First");
        let input = STANDARD.encode(format!("{first}\r\nbad\n{first}\nvless://broken\n{last}"));
        assert_eq!(links(&input), vec![first, last]);
        assert_eq!(parsed(&input)["label"], "First");
        assert_eq!(
            summary(first).unwrap(),
            json!({"server":"a.example:443","protocol":"trojan","label":"First"})
        );
    }

    #[test]
    fn tcp_timing_and_server_choice_without_network() {
        let servers: Vec<String> = vec!["socks://a".into(), "socks://b".into(), "hy2://p@c".into()];
        assert_eq!(
            ping_with(&servers[0], |host, port| {
                assert_eq!((host, port), ("a", 1080));
                Some(Duration::from_millis(85))
            }),
            Some(85)
        );
        assert_eq!(
            ping_with(&servers[2], |_, _| panic!("UDP has no TCP probe")),
            None
        );
        assert_eq!(choose(&servers, &[Some(75), Some(14), None]), 1);
        assert_eq!(choose(&servers, &[Some(0), Some(0), None]), 0);
        assert_eq!(choose(&servers, &[None, None, None]), 2);
        assert_eq!(choose(&servers[..2], &[None, None]), 0);
        assert!(ping_all(&[]).is_empty());
    }
}
