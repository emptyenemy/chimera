//! Built-in Telegram proxy. A single Chimera server owns the listener, sockets and counters.
//! Protocol based on Flowseal/tg-ws-proxy 1.12.0 (MIT, see tg/LICENSE).

mod cloud;
mod relay;
mod tls;

use crate::{Context, read_json, write_json};
use anyhow::{Context as _, Result, bail, ensure};
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use tokio::sync::oneshot;

pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-native");

fn tls_config() -> tokio_rustls::rustls::ClientConfig {
    use tokio_rustls::rustls::{ClientConfig, RootCertStore, crypto::ring};
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    // reqwest and tokio-rustls share the ring backend in Chimera.
    #[allow(deprecated)]
    let provider = ring::default_provider();
    ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .expect("rustls defaults")
        .with_root_certificates(roots)
        .with_no_client_auth()
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(default)]
struct Config {
    host: String,
    port: u16,
    secret: String,
    autostart: bool,
    disable_secure: bool,
    fallback_cfproxy: bool,
    cfproxy_h2_media: bool,
    cfproxy_http_fallback: bool,
    cfproxy_user_domains: Vec<String>,
    cfproxy_worker_domains: Vec<String>,
    fake_tls_domain: String,
    dc_redirects: BTreeMap<u16, Ipv4Addr>,
    proxy_protocol: bool,
    force_test_dc: bool,
}

impl Default for Config {
    fn default() -> Self {
        let redirect = Ipv4Addr::new(149, 154, 167, 220);
        Self {
            host: "127.0.0.1".into(),
            port: 1443,
            secret: String::new(),
            autostart: false,
            disable_secure: false,
            fallback_cfproxy: true,
            cfproxy_h2_media: true,
            cfproxy_http_fallback: false,
            cfproxy_user_domains: vec![],
            cfproxy_worker_domains: vec![],
            fake_tls_domain: String::new(),
            dc_redirects: BTreeMap::from([(2, redirect), (4, redirect)]),
            proxy_protocol: false,
            force_test_dc: false,
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, byte| {
            write!(s, "{byte:02x}").expect("writing to a String");
            s
        })
}

fn new_secret() -> String {
    let mut bytes = [0; 16];
    rand::rng().fill_bytes(&mut bytes);
    hex(&bytes)
}

fn domain(input: &str) -> Option<String> {
    let text = input.trim();
    if !text
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-'))
    {
        return None;
    }
    let d = idna::domain_to_ascii(text).ok()?.to_ascii_lowercase();
    let (_, tld) = d.rsplit_once('.')?;
    if d.len() > 253
        || tld.len() < 2
        || !tld.bytes().any(|b| b.is_ascii_alphabetic())
        || d.split('.')
            .any(|l| l.is_empty() || l.len() > 63 || l.starts_with('-') || l.ends_with('-'))
    {
        return None;
    }
    Some(d)
}

fn checked_domain(ctx: &Context, value: &str) -> Result<String> {
    domain(value).with_context(|| {
        ctx.tr("err.tgproxy.manager.invalid_domain")
            .replace("{p0}", "…")
    })
}

fn domains(ctx: &Context, input: &Value) -> Result<Vec<String>> {
    if input.is_null() {
        return Ok(vec![]);
    }
    let mut out = vec![];
    for v in input
        .as_array()
        .map_or_else(|| std::slice::from_ref(input), Vec::as_slice)
    {
        let s = v.as_str().with_context(|| {
            ctx.tr("err.tgproxy.manager.domain_lists_must_be_a_string_or_a_list_of_strin")
        })?;
        for entry in s
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .filter(|s| !s.is_empty())
        {
            let item = checked_domain(ctx, entry)?;
            if !out.contains(&item) {
                out.push(item)
            }
        }
    }
    Ok(out)
}

fn message<'a>(ctx: &Context, ru: &'a str, en: &'a str) -> &'a str {
    if ctx.lang == "en" { en } else { ru }
}

fn parse_bool(ctx: &Context, s: &str) -> Result<bool> {
    match s.trim().to_lowercase().as_str() {
        "true" | "on" | "yes" | "1" | "да" => Ok(true),
        "false" | "off" | "no" | "0" | "нет" => Ok(false),
        _ => bail!("{}", ctx.tr("cli.usage.need_onoff")),
    }
}

impl Config {
    fn parse(ctx: &Context, mut v: Value) -> Result<Self> {
        ensure!(
            v.is_object(),
            "{}",
            ctx.tr("err.tgproxy.manager.options_must_be_a_settings_object")
        );
        for k in ["cfproxy_user_domains", "cfproxy_worker_domains"] {
            if let Some(value) = v.get_mut(k) {
                *value = json!(domains(ctx, value)?);
            }
        }
        let mut cfg: Self = serde_json::from_value(v).map_err(|_| {
            anyhow::anyhow!(message(
                ctx,
                "Неверные настройки Telegram-прокси",
                "Invalid Telegram proxy settings"
            ))
        })?;
        ensure!(
            cfg.port > 0,
            "{}",
            ctx.tr("err.tgproxy.manager.the_port_must_be_a_number_from_1_to_65535")
        );
        cfg.host = match cfg.host.trim().parse::<IpAddr>() {
            Ok(ip) => ip.to_string(),
            Err(_) if cfg.host.trim().eq_ignore_ascii_case("localhost") => "localhost".into(),
            Err(_) => checked_domain(ctx, &cfg.host)?,
        };
        let s = cfg.secret.trim().to_ascii_lowercase();
        let s = if s.len() == 34 && (s.starts_with("dd") || s.starts_with("ee")) {
            &s[2..]
        } else {
            &s
        };
        ensure!(
            cfg.secret.is_empty() || (s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())),
            "{}",
            ctx.tr("err.tgproxy.manager.the_secret_must_contain_32_hex_characters_or_34")
        );
        cfg.secret = s.to_owned();
        cfg.fake_tls_domain = if cfg.fake_tls_domain.trim().is_empty() {
            String::new()
        } else {
            checked_domain(ctx, &cfg.fake_tls_domain)?
        };
        ensure!(
            cfg.dc_redirects
                .keys()
                .all(|&k| k > 0 && k <= i16::MAX as u16),
            "{}",
            ctx.tr("err.tgproxy.manager.invalid_dc_number")
                .replace("{p0}", "1..32767")
        );
        Ok(cfg)
    }

    fn key(&self) -> Result<[u8; 16]> {
        let mut bytes = [0; 16];
        ensure!(
            self.secret.len() == 32 && self.secret.is_ascii(),
            "Invalid Telegram secret"
        );
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = u8::from_str_radix(&self.secret[2 * i..2 * i + 2], 16)?;
        }
        Ok(bytes)
    }

    fn link(&self) -> String {
        let host = match self.host.as_str() {
            "0.0.0.0" => "127.0.0.1",
            "::" => "::1",
            other => other,
        };
        let prefix = if self.fake_tls_domain.is_empty() {
            "dd"
        } else {
            "ee"
        };
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("server", host)
            .append_pair("port", &self.port.to_string())
            .append_pair(
                "secret",
                &format!(
                    "{prefix}{}{}",
                    self.secret,
                    hex(self.fake_tls_domain.as_bytes())
                ),
            )
            .finish();
        format!("tg://proxy?{query}")
    }

    fn state(&self, ctx: &Context, running: bool) -> Value {
        let mut v = json!(self);
        v["running"] = json!(running);
        v["version"] = json!(VERSION);
        v["link"] = Value::Null;
        v["error"] = Value::Null;
        if ctx.show_secrets && !self.secret.is_empty() {
            v["link"] = json!(self.link())
        } else {
            v["secret"] = Value::Null;
        }
        v
    }

    fn update(&self, ctx: &Context, cmd: &str, args: &[String]) -> Result<Self> {
        let mut v = json!(self);
        match cmd {
            "regen-secret" if args.is_empty() => v["secret"] = json!(new_secret()),
            "config" => {
                let mut args = args.iter();
                while let Some(flag) = args.next() {
                    let (key, value) = match flag.split_once('=') {
                        Some(pair) => pair,
                        None => (
                            flag.as_str(),
                            args.next().context("Missing option value")?.as_str(),
                        ),
                    };
                    match key {
                        "--host" => {
                            v["host"] = json!(if value.trim().is_empty() {
                                "127.0.0.1"
                            } else {
                                value.trim()
                            })
                        }
                        "--port" => {
                            v["port"] =
                                json!(value.trim().parse::<u16>().with_context(|| ctx.tr(
                                    "err.tgproxy.manager.the_port_must_be_a_number_from_1_to_65535"
                                ))?)
                        }
                        "--secret" => {
                            ensure!(
                                !value.is_empty(), "{}",
                                ctx.tr("err.tgproxy.manager.the_secret_must_contain_32_hex_characters_or_34")
                            );
                            v["secret"] = json!(value)
                        }
                        "--autostart" => v["autostart"] = json!(parse_bool(ctx, value)?),
                        _ => bail!(
                            "{}",
                            message(
                                ctx,
                                "Неизвестный параметр Telegram",
                                "Unknown Telegram option"
                            )
                        ),
                    }
                }
            }
            "advanced" if !args.is_empty() => {
                for pair in args {
                    let (key, text) = pair
                        .split_once('=')
                        .with_context(|| ctx.tr("cli.usage.need_kv").replace("{item}", "…"))?;
                    let key = key.trim();
                    v[key] = match key {
                        "disable_secure" | "fallback_cfproxy" | "cfproxy_h2_media" | "cfproxy_http_fallback" | "proxy_protocol"
                        | "force_test_dc" => json!(parse_bool(ctx, text)?),
                        "dc_redirects" => serde_json::from_str(text)
                            .with_context(|| ctx.tr("err.tgproxy.manager.dc_redirects_must_be_an_object_mapping_dc_number"))?,
                        "cfproxy_user_domains" | "cfproxy_worker_domains" | "fake_tls_domain" =>
                            serde_json::from_str(text).unwrap_or_else(|_| json!(text)),
                        _ => bail!("{}", message(ctx, "Неизвестная настройка Telegram", "Unknown advanced Telegram setting")),
                    };
                }
            }
            _ => bail!(
                "{}",
                message(ctx, "Неверные аргументы tg", "Invalid tg arguments")
            ),
        }
        Self::parse(ctx, v)
    }
}

pub fn normalize(ctx: &Context, input: &Value) -> Result<Value> {
    Ok(json!(Config::parse(ctx, input.clone())?))
}

#[derive(Default)]
struct Stats {
    active: AtomicU64,
    total: AtomicU64,
    ws: AtomicU64,
    h2: AtomicU64,
    cfproxy: AtomicU64,
    tcp_fallback: AtomicU64,
    up: AtomicU64,
    down: AtomicU64,
}

fn human_bytes(mut n: f64) -> String {
    for unit in ["B", "KB", "MB", "GB"] {
        if n < 1024.0 {
            return format!("{n:.1}{unit}");
        }
        n /= 1024.0;
    }
    format!("{n:.1}TB")
}

impl Stats {
    fn report(&self) -> Value {
        json!({
            "active": self.active.load(Relaxed),
            "total": self.total.load(Relaxed),
            "ws": self.ws.load(Relaxed),
            "h2": self.h2.load(Relaxed),
            "cfproxy": self.cfproxy.load(Relaxed),
            "tcp_fallback": self.tcp_fallback.load(Relaxed),
            "up": human_bytes(self.up.load(Relaxed) as f64),
            "down": human_bytes(self.down.load(Relaxed) as f64),
        })
    }
}

// One process owns the control server. Key by the data path to isolate portable instances.
static RUNNING: LazyLock<Mutex<HashMap<PathBuf, Worker>>> = LazyLock::new(Default::default);

struct Worker {
    stop: oneshot::Sender<()>,
    thread: thread::JoinHandle<()>,
    stats: Arc<Stats>,
    config: Config,
}

impl Worker {
    fn start(ctx: &Context, config: &Config) -> Result<Self> {
        let key = config.key()?;
        let listener = TcpListener::bind((config.host.as_str(), config.port)).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse {
                let key =
                    "msg.modules.tgproxy.manager.port_is_occupied_by_another_application_change_t";
                anyhow::anyhow!(ctx.tr(key).replace("{p0}", &config.port.to_string()))
            } else {
                e.into()
            }
        })?;
        listener.set_nonblocking(true)?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let listener = {
            let _guard = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let (stop, rx) = oneshot::channel();
        let stats = Arc::new(Stats::default());
        let shared = stats.clone();
        let cfg = config.clone();
        let log = ctx.data.join("logs/tgproxy.log");
        let thread = thread::Builder::new()
            .name("chimera-tg".into())
            .spawn(move || {
                runtime.block_on(relay::serve(listener, rx, cfg, key, shared, log));
                runtime.shutdown_timeout(std::time::Duration::from_secs(2));
            })?;
        Ok(Self {
            stop,
            thread,
            stats,
            config: config.clone(),
        })
    }

    fn stop(self) -> Result<()> {
        let _ = self.stop.send(());
        self.thread
            .join()
            .map_err(|_| anyhow::anyhow!("Telegram proxy thread failed"))
    }
}

fn with_workers<T>(op: impl FnOnce(&mut HashMap<PathBuf, Worker>) -> Result<T>) -> Result<T> {
    let mut workers = RUNNING
        .lock()
        .map_err(|_| anyhow::anyhow!("Telegram proxy state unavailable"))?;
    workers.retain(|_, w| !w.thread.is_finished());
    op(&mut workers)
}

fn load(ctx: &Context) -> Result<Config> {
    let path = ctx.data.join("tgproxy.json");
    let source = if ctx.data != ctx.root.join("data") || path.try_exists()? {
        path
    } else {
        ctx.root.join("modules/tgproxy/state.json")
    };
    Config::parse(ctx, read_json(&source, json!({}))?)
}

fn persist(ctx: &Context, workers: &mut HashMap<PathBuf, Worker>, cfg: Config) -> Result<Config> {
    replace(ctx, workers, cfg, Worker::start)
}

fn replace(
    ctx: &Context,
    workers: &mut HashMap<PathBuf, Worker>,
    mut cfg: Config,
    start: impl Fn(&Context, &Config) -> Result<Worker>,
) -> Result<Config> {
    if cfg.secret.is_empty() {
        cfg.secret = new_secret();
    }
    let path = ctx.data.join("tgproxy.json");
    let Some(old) = workers.remove(&ctx.data) else {
        write_json(&path, &json!(cfg))?;
        return Ok(cfg);
    };
    if old.config == cfg {
        workers.insert(ctx.data.clone(), old);
        write_json(&path, &json!(cfg))?;
        return Ok(cfg);
    }
    let previous = old.config.clone();
    old.stop()?;
    // Only commit the new settings after the new listener successfully bound.
    let replacement = start(ctx, &cfg).and_then(|worker| {
        if let Err(e) = write_json(&path, &json!(cfg)) {
            worker.stop()?;
            return Err(e);
        }
        Ok(worker)
    });
    let worker = match replacement {
        Ok(w) => w,
        Err(e) => {
            let previous =
                start(ctx, &previous).context("Failed to restore prior Telegram listener")?;
            workers.insert(ctx.data.clone(), previous);
            return Err(e);
        }
    };
    workers.insert(ctx.data.clone(), worker);
    Ok(cfg)
}

pub fn restore(ctx: &Context, input: &Value) -> Result<Value> {
    let cfg = Config::parse(ctx, input.clone())?;
    with_workers(|workers| {
        Ok(persist(ctx, workers, cfg)?.state(ctx, workers.contains_key(&ctx.data)))
    })
}

pub fn shutdown(ctx: &Context) -> Result<()> {
    with_workers(|workers| {
        if let Some(worker) = workers.remove(&ctx.data) {
            worker.stop()?;
        }
        Ok(())
    })
}

pub fn autostart(ctx: &Context) -> Result<()> {
    if load(ctx)?.autostart {
        run(ctx, &["tg".into(), "start".into()])?;
    }
    Ok(())
}

pub fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    let [group, action, rest @ ..] = args else {
        bail!("tg <action>")
    };
    ensure!(group == "tg", "tg <action>");
    with_workers(|workers| {
        let action = action.as_str();
        if action == "stats" && rest.is_empty() {
            return Ok(workers
                .get(&ctx.data)
                .map_or_else(|| Stats::default().report(), |w| w.stats.report()));
        }
        if action == "stop"
            && rest.is_empty()
            && let Some(worker) = workers.remove(&ctx.data)
        {
            worker.stop()?;
        }
        let mut cfg = load(ctx)?;
        match action {
            "state" | "stop" if rest.is_empty() => {}
            "link" | "start" if rest.is_empty() => {
                if cfg.secret.is_empty() || !ctx.data.join("tgproxy.json").exists() {
                    cfg = persist(ctx, workers, cfg)?;
                }
                if action == "link" {
                    return Ok(json!({"link":cfg.link()}));
                }
                if !workers.contains_key(&ctx.data) {
                    workers.insert(ctx.data.clone(), Worker::start(ctx, &cfg)?);
                }
            }
            "config" | "advanced" | "regen-secret" => {
                cfg = persist(ctx, workers, cfg.update(ctx, action, rest)?)?
            }
            _ => bail!(
                "{}",
                message(ctx, "Неверная команда tg", "Invalid tg command")
            ),
        }
        Ok(cfg.state(ctx, workers.contains_key(&ctx.data)))
    })
}

#[cfg(test)]
mod tests;
