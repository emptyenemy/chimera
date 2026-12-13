//! User proxy settings, subscriptions, and the lifetime of the sing-box child.
//! Live runtime state is kept per profile, separate from the portable JSON.
pub(crate) mod parser;
mod process;
mod routing;
mod system;

pub use system::{pac_url, system_pac_url, system_proxy_mode};

use crate::{Context, components, lists, read_json, write_json};
use anyhow::{Result, anyhow, bail, ensure};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::PathBuf;
use std::process::Child;
use std::sync::{Arc, LazyLock};

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Config {
    link: String,
    lists: Vec<String>,
    apps: Vec<String>,
    autostart: bool,
    mode: String,
    socks_port: u16,
    subscription: String,
    servers: Vec<String>,
    // Absent means the country default has not been decided yet. An explicit
    // empty list must survive future provider changes and restarts.
    #[serde(skip_serializing_if = "Option::is_none")]
    direct_lists: Option<Vec<String>>,
    tun_ipv6: bool,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            link: String::new(),
            lists: vec![],
            apps: vec![],
            autostart: false,
            mode: "pac".into(),
            socks_port: 2080,
            subscription: String::new(),
            servers: vec![],
            direct_lists: None,
            tun_ipv6: false,
            extra: BTreeMap::new(),
        }
    }
}
impl Config {
    fn parse(value: Value) -> Result<Self> {
        let cfg: Self =
            serde_json::from_value(value).map_err(|_| anyhow!("Invalid proxy settings"))?;
        ensure!(
            cfg.socks_port != 0 && cfg.servers.len() <= 200,
            "Invalid proxy port or subscription size"
        );
        ensure!(
            cfg.lists
                .iter()
                .chain(cfg.direct())
                .all(|n| lists::valid_name(n)),
            "Invalid list name"
        );
        Ok(cfg)
    }
    fn load(ctx: &Context) -> Result<Self> {
        Self::parse(read_json(&ctx.data.join("proxy.json"), json!({}))?)
    }
    fn save(&self, ctx: &Context) -> Result<()> {
        write_json(&ctx.data.join("proxy.json"), &serde_json::to_value(self)?)
    }
    fn direct(&self) -> &[String] {
        self.direct_lists.as_deref().unwrap_or_default()
    }
    fn pac(&self) -> bool {
        !matches!(self.mode.as_str(), "split" | "tun")
    }

    fn set_link(&mut self, ctx: &Context, raw: &str) -> Result<Option<Vec<Option<u64>>>> {
        let raw = raw.trim();
        let subscription = parser::is_subscription_url(raw);
        let mut servers = if subscription {
            parser::links(&parser::fetch(raw).map_err(|e| translate(ctx, e))?)
        } else if raw.matches("://").count() != 1 || raw.contains('\n') {
            parser::links(raw)
        } else {
            vec![]
        };
        if subscription && servers.is_empty() {
            bail!("{}", ctx.tr("err.proxy.subscription.empty"));
        }
        let pings = if subscription || servers.len() > 1 {
            let pings = parser::ping_all(&servers);
            self.link = servers[parser::choose(&servers, &pings)].clone();
            Some(pings)
        } else {
            // A base64 subscription can contain just one server.
            let link = if !raw.is_empty() && parser::parse_link(raw).is_err() && servers.len() == 1
            {
                servers[0].as_str()
            } else {
                raw
            };
            if !link.is_empty() {
                parser::parse_link(link).map_err(|e| translate(ctx, e))?;
            }
            self.link = link.into();
            servers.clear();
            None
        };
        self.servers = servers;
        self.subscription = if subscription {
            raw.into()
        } else {
            String::new()
        };
        Ok(pings)
    }
}

#[derive(Default)]
struct Runtime {
    child: Option<Child>,
    pac: bool,
    error: Option<String>,
    pings: HashMap<String, Option<u64>>,
    failover: Failover,
    last_switch: Value,
}
impl Runtime {
    fn remember_pings(&mut self, cfg: &Config, pings: Vec<Option<u64>>) {
        self.pings = cfg.servers.iter().cloned().zip(pings).collect();
    }
}

type Profile = Arc<Mutex<Runtime>>;
fn runtime(ctx: &Context) -> Profile {
    static PROFILES: LazyLock<Mutex<HashMap<PathBuf, Profile>>> = LazyLock::new(Mutex::default);
    PROFILES.lock().entry(ctx.data.clone()).or_default().clone()
}

fn translate(ctx: &Context, error: anyhow::Error) -> anyhow::Error {
    let key = error.to_string();
    let msg = if key.starts_with("err.proxy.") {
        ctx.tr(&key)
    } else {
        "Invalid proxy configuration".into()
    };
    anyhow!(
        "{}",
        msg.replace("{p0}", "?")
            .replace("{p1}", "?")
            .replace("{error}", "—")
    )
}

fn filter_lists(ctx: &Context, names: &[String]) -> Result<Vec<String>> {
    if names.is_empty() {
        return Ok(vec![]);
    }
    let valid = lists::available_lists(ctx)?;
    Ok(names
        .iter()
        .filter(|n| valid.contains(n))
        .cloned()
        .collect())
}
pub(crate) fn valid_app(name: &str) -> bool {
    name.trim() == name
        && !matches!(name, "" | "." | "..")
        && !name
            .chars()
            .any(|c| c.is_control() || r#"\/:*?"<>|"#.contains(c))
        && (!cfg!(windows) || (name.len() > 4 && name.to_ascii_lowercase().ends_with(".exe")))
}
fn apps(names: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    names
        .iter()
        .map(|n| n.trim())
        .filter(|n| valid_app(n) && seen.insert(n.to_lowercase()))
        .map(str::to_owned)
        .collect()
}

fn mask(ctx: &Context, s: &str) -> String {
    if ctx.show_secrets || s.is_empty() {
        return s.into();
    }
    let scheme = s
        .split_once("://")
        .map(|(scheme, _)| scheme)
        .filter(|s| {
            s.len() <= 20
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
        })
        .map(|s| format!("{s}://"))
        .unwrap_or_default();
    format!("{}{}", scheme, ctx.tr("msg.modules.control.hidden"))
}
fn rows(cfg: &Config, rt: &Runtime) -> Value {
    Value::Array(
        cfg.servers
            .iter()
            .enumerate()
            .map(|(i, server)| {
                let mut row = parser::summary(server)
                    .unwrap_or_else(|_| json!({"label":"?","server":"?","protocol":"?"}));
                row["index"] = json!(i);
                row["current"] = json!(server == &cfg.link);
                row["ms"] = json!(rt.pings.get(server));
                row
            })
            .collect(),
    )
}
fn describe(ctx: &Context, cfg: &Config, rt: &mut Runtime) -> Result<Value> {
    let (running, external) = process::status(ctx, rt);
    let mut error = rt.error.clone();
    let mut parsed = Value::Null;
    if !cfg.link.is_empty() {
        match parser::parse_link(&cfg.link) {
            Ok(p) => {
                let transport = match p["outbound"]["transport"]["type"].as_str() {
                    Some(t @ ("ws" | "grpc" | "http" | "httpupgrade" | "quic" | "tcp")) => Some(t),
                    _ if matches!(p["protocol"].as_str(), Some("vless" | "vmess" | "trojan")) => {
                        Some("tcp")
                    }
                    _ => None,
                };
                parsed = json!({"label":p["label"],"protocol":p["protocol"],"server":p["server"],"security":p["security"],"transport":transport});
            }
            Err(e) => {
                error = Some(
                    ctx.tr("msg.modules.proxy.manager.could_not_parse_the_link")
                        .replace("{p0}", &translate(ctx, e).to_string()),
                )
            }
        }
    }
    let names = filter_lists(ctx, &cfg.lists)?;
    let (domains, ips) = match lists::split_lists(ctx, &names) {
        Ok(pair) => pair,
        Err(e) => {
            error = Some(e.to_string());
            Default::default()
        }
    };
    Ok(json!({
        "running":running,"external":external,"link":mask(ctx,&cfg.link),"parsed":parsed,
        "subscription":mask(ctx,&cfg.subscription),"servers":rows(cfg,rt),"last_switch":rt.last_switch,
        "lists":cfg.lists,"direct_lists":cfg.direct(),"apps":cfg.apps,
        "domains":domains.len(),"ips":ips.len(),"all_lists":lists::available_lists(ctx)?,
        "core":process::core(ctx),"autostart":cfg.autostart,"tun_ipv6":cfg.tun_ipv6,
        "mode":cfg.mode,"socks_port":cfg.socks_port,"needs_admin":!cfg.pac(),"error":error
    }))
}
pub fn state(ctx: &Context) -> Result<Value> {
    let profile = runtime(ctx);
    let mut rt = profile.lock();
    describe(ctx, &Config::load(ctx)?, &mut rt)
}
pub type PacRoute = (u16, Vec<String>, Vec<String>);
pub fn pac_route(ctx: &Context) -> Result<Option<PacRoute>> {
    let profile = runtime(ctx);
    let mut rt = profile.lock();
    let cfg = Config::load(ctx)?;
    if !cfg.pac() || cfg.lists.is_empty() || process::status(ctx, &mut rt) != (true, false) {
        return Ok(None);
    }
    Ok(Some((
        cfg.socks_port,
        cfg.lists,
        cfg.direct_lists.unwrap_or_default(),
    )))
}

pub fn is_running(ctx: &Context) -> bool {
    process::status(ctx, &mut runtime(ctx).lock()) == (true, false)
}

pub fn restart_if_running(ctx: &Context) -> Result<bool> {
    let profile = runtime(ctx);
    let mut rt = profile.lock();
    if process::status(ctx, &mut rt) != (true, false) {
        return Ok(false);
    }
    process::start(ctx, &mut rt, &Config::load(ctx)?)?;
    Ok(true)
}

enum Apply {
    Save,
    Rules,
    Restart,
}
fn update(
    ctx: &Context,
    rt: &mut Runtime,
    old: &Config,
    new: &Config,
    action: Apply,
) -> Result<()> {
    let active = !matches!(action, Apply::Save) && process::status(ctx, rt) == (true, false);
    new.save(ctx)?;
    if !active {
        return Ok(());
    }
    let apply = |rt: &mut Runtime, cfg: &Config| -> Result<()> {
        match action {
            Apply::Save => Ok(()),
            Apply::Rules => {
                routing::write_rules(ctx, cfg)?;
                if cfg.pac() {
                    system::refresh();
                }
                Ok(())
            }
            Apply::Restart if cfg.link.is_empty() => process::stop(ctx, rt),
            Apply::Restart => process::start(ctx, rt, cfg),
        }
    };
    if let Err(e) = apply(rt, new) {
        old.save(ctx)?;
        if (matches!(action, Apply::Rules) || !process::current(rt))
            && let Err(rollback) = apply(rt, old)
        {
            bail!("{e}. Rollback: {rollback}");
        }
        return Err(e);
    }
    Ok(())
}

pub fn reload_lists(ctx: &Context) -> Result<()> {
    let profile = runtime(ctx);
    let mut rt = profile.lock();
    if process::status(ctx, &mut rt) == (true, false) {
        let cfg = Config::load(ctx)?;
        routing::write_rules(ctx, &cfg)?;
        if cfg.pac() {
            system::refresh();
        }
    }
    Ok(())
}
pub fn set_selections(ctx: &Context, lists: &[String], direct_lists: &[String]) -> Result<()> {
    let profile = runtime(ctx);
    let mut rt = profile.lock();
    let old = Config::load(ctx)?;
    let new = Config {
        lists: filter_lists(ctx, lists)?,
        direct_lists: if old.direct_lists.is_some() || !direct_lists.is_empty() {
            Some(filter_lists(ctx, direct_lists)?)
        } else {
            None
        },
        ..old.clone()
    };
    update(ctx, &mut rt, &old, &new, Apply::Rules)
}
pub fn direct_decided(ctx: &Context) -> Result<bool> {
    Ok(read_json(&ctx.data.join("proxy.json"), json!({}))?
        .get("direct_lists")
        .is_some())
}
pub fn settle_direct_default(ctx: &Context, country: &str) -> Result<bool> {
    let country = country.trim();
    if country.len() != 2 || !country.bytes().all(|c| c.is_ascii_alphabetic()) {
        return Ok(false);
    }
    let _guard = crate::mutation_lock().lock();
    let profile = runtime(ctx);
    let mut rt = profile.lock();
    if direct_decided(ctx)? {
        return Ok(false);
    }
    let old = Config::load(ctx)?;
    let mut new = old.clone();
    new.direct_lists = Some(if country.eq_ignore_ascii_case("RU") {
        filter_lists(ctx, &["russia-direct".into()])?
    } else {
        vec![]
    });
    update(ctx, &mut rt, &old, &new, Apply::Rules)?;
    drop(rt);
    if new.direct() == old.direct() {
        return Ok(true);
    }
    let errors = lists::direct_changed(ctx);
    ensure!(
        errors.is_empty(),
        "Direct list refresh failed: {}",
        json!(errors)
    );
    Ok(true)
}
/// Location lookup is reserved for an explicit start, never autostart, a
/// trial, failover or restart. The lookup also reads proxy state, so do not
/// hold the profile mutex while waiting for it.
pub fn explicit_start(ctx: &Context) -> Result<Value> {
    let cfg = Config::load(ctx)?;
    let any_running = process::status(ctx, &mut runtime(ctx).lock()).0;
    if cfg.direct_lists.is_none()
        && !cfg.link.is_empty()
        && (cfg.pac() || crate::is_admin())
        && (!cfg.pac() || system::desktop_available())
        && parser::parse_link(&cfg.link).is_ok()
        && !any_running
        && let Some(country) = crate::fix::provider_country(ctx)
    {
        settle_direct_default(ctx, &country)?;
    }
    run(ctx, &["proxy".into(), "start".into()])
}

pub fn restore(ctx: &Context, value: &Value) -> Result<Value> {
    let profile = runtime(ctx);
    let mut rt = profile.lock();
    ensure!(
        process::status(ctx, &mut rt) != (true, true),
        "{}",
        ctx.tr("err.backup.foreign_proxy")
    );
    let old = Config::load(ctx)?;
    let cfg = Config::parse(value.clone())?;
    if !cfg.link.is_empty() {
        parser::parse_link(&cfg.link).map_err(|e| translate(ctx, e))?;
    }
    update(ctx, &mut rt, &old, &cfg, Apply::Restart)?;
    describe(ctx, &cfg, &mut rt)
}

/// A crashed core must not leave the desktop pointed at a dead SOCKS port.
/// Only a process started by this host sets the PAC ownership flag.
pub fn poll(ctx: &Context) -> Result<()> {
    let profile = runtime(ctx);
    let Some(mut rt) = profile.try_lock() else {
        return Ok(());
    };
    if !process::current(&mut rt) && rt.pac {
        system::disable(ctx)?;
        rt.pac = false;
    }
    Ok(())
}
pub fn shutdown(ctx: &Context) -> Result<()> {
    process::stop(ctx, &mut runtime(ctx).lock())
}
pub fn autostart(ctx: &Context) -> Result<()> {
    let profile = runtime(ctx);
    let mut rt = profile.lock();
    let cfg = Config::load(ctx)?;
    if process::status(ctx, &mut rt).0 {
        return Ok(());
    }
    if !system::desktop_available() && cfg.pac() {
        return Ok(());
    }
    system::cleanup_stale(ctx)?;
    if cfg.autostart && !cfg.link.is_empty() {
        process::start(ctx, &mut rt, &cfg)?;
    }
    Ok(())
}

/// Keep credentials out of acknowledgements, including when a user explicitly
/// requested the unmasked machine-readable response.
pub fn render(ctx: &Context, action: &str, data: &Value) -> String {
    match action {
        "link" => ctx.tr(if data["link"] == "" {
            "cli.proxy.link_cleared"
        } else {
            "cli.proxy.link_saved"
        }),
        "servers" => {
            let Some(entries) = data.as_array().filter(|a| !a.is_empty()) else {
                return ctx.tr("cli.proxy.no_servers");
            };
            entries
                .iter()
                .map(|row| {
                    let ping = if let Some(ms) = row["ms"].as_u64() {
                        ctx.tr("cli.proxy.ping_ms").replace("{ms}", &ms.to_string())
                    } else {
                        ctx.tr("cli.proxy.ping_none")
                    };
                    let mut line = ctx
                        .tr("cli.proxy.server_row")
                        .replace("{n}", &row["index"].to_string())
                        .replace("{ping}", &ping)
                        .replace("{protocol}", row["protocol"].as_str().unwrap_or("?"))
                        .replace("{server}", row["server"].as_str().unwrap_or("?"))
                        .replace("{label}", row["label"].as_str().unwrap_or("?"));
                    if row["current"] == true {
                        line.push(' ');
                        line.push_str(&ctx.tr("cli.proxy.current"));
                    }
                    line
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        "apps-running" => data
            .as_array()
            .into_iter()
            .flatten()
            .map(|app| format!("{} × {}", app["name"].as_str().unwrap_or("?"), app["count"]))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => serde_json::to_string_pretty(data).unwrap_or_default(),
    }
}

fn onoff(ctx: &Context, s: &str) -> Result<bool> {
    match s.trim().to_lowercase().as_str() {
        "on" | "true" | "1" | "yes" | "да" => Ok(true),
        "off" | "false" | "0" | "no" | "нет" => Ok(false),
        _ => bail!("{}", ctx.tr("cli.usage.need_onoff")),
    }
}
pub fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    let action = args.get(1).map(String::as_str).unwrap_or_default();
    let rest = args.get(2..).unwrap_or_default();
    let first = || {
        rest.first()
            .map(String::as_str)
            .ok_or_else(|| anyhow!("Missing proxy argument"))
    };
    match action {
        "state" => return state(ctx),
        "apps-running" => return Ok(process::apps()),
        "servers" => {
            let cfg = Config::load(ctx)?;
            let pings = parser::ping_all(&cfg.servers);
            let profile = runtime(ctx);
            let mut rt = profile.lock();
            let current = Config::load(ctx)?;
            if cfg.servers == current.servers {
                rt.remember_pings(&current, pings);
            }
            return Ok(rows(&current, &rt));
        }
        "stop" => {
            shutdown(ctx)?;
            return state(ctx);
        }
        "core-download" => {
            let entry = components::install(ctx, "singbox", "pinned")?;
            let mut core = process::core(ctx);
            if entry["restart_required"] == true || is_running(ctx) {
                core["restart_required"] = json!(true);
                core["message"] = json!(ctx.tr(
                    "msg.modules.proxy.manager.sing_box_updated_restart_the_running_proxy_to_us"
                ));
            }
            return Ok(core);
        }
        _ => {}
    }
    let profile = runtime(ctx);
    let mut rt = profile.lock();
    let old = Config::load(ctx)?;
    let mut cfg = old.clone();
    let mut measurements = None;
    let apply = match action {
        "start" => {
            process::start(ctx, &mut rt, &cfg)?;
            return describe(ctx, &cfg, &mut rt);
        }
        "link" | "subscription" => {
            let raw = if action == "subscription" {
                ensure!(
                    !cfg.subscription.is_empty(),
                    "{}",
                    ctx.tr("err.proxy.subscription.none")
                );
                cfg.subscription.clone()
            } else if rest.iter().any(|s| s == "--clear") {
                String::new()
            } else if first()? == "-" {
                let mut s = String::new();
                std::io::stdin()
                    .take((2 << 20) + 1)
                    .read_to_string(&mut s)?;
                ensure!(
                    s.len() <= 2 << 20,
                    "{}",
                    ctx.tr("err.proxy.subscription.too_big")
                );
                s
            } else {
                first()?.into()
            };
            measurements = Some(cfg.set_link(ctx, &raw)?.unwrap_or_default());
            Apply::Restart
        }
        "fastest" | "server" => {
            let index = if action == "fastest" {
                ensure!(
                    !cfg.servers.is_empty(),
                    "{}",
                    ctx.tr("err.proxy.subscription.none")
                );
                let pings = parser::ping_all(&cfg.servers);
                let best = parser::choose(&cfg.servers, &pings);
                measurements = Some(pings);
                best
            } else {
                first()?.parse().unwrap_or(usize::MAX)
            };
            cfg.link = cfg
                .servers
                .get(index)
                .ok_or_else(|| anyhow!("{}", ctx.tr("err.proxy.subscription.no_server")))?
                .clone();
            Apply::Restart
        }
        "autostart" => {
            cfg.autostart = onoff(ctx, first()?)?;
            Apply::Save
        }
        "ipv6" => {
            cfg.tun_ipv6 = onoff(ctx, first()?)?;
            if !cfg.pac() && old.tun_ipv6 != cfg.tun_ipv6 {
                Apply::Restart
            } else {
                Apply::Save
            }
        }
        "apps" => {
            cfg.apps = apps(rest);
            if cfg.mode == "split" {
                Apply::Restart
            } else {
                Apply::Save
            }
        }
        "mode" => {
            let mode = first()?;
            ensure!(
                matches!(mode, "pac" | "split" | "tun"),
                "{}",
                ctx.tr("err.proxy.manager.mode_must_be_pac_split_or_tun")
            );
            cfg.mode = mode.into();
            Apply::Restart
        }
        "lists" => {
            cfg.lists = filter_lists(ctx, rest)?;
            Apply::Rules
        }
        "direct" => {
            cfg.direct_lists = Some(filter_lists(ctx, rest)?);
            Apply::Rules
        }
        _ => bail!("Unknown proxy action"),
    };
    update(ctx, &mut rt, &old, &cfg, apply)?;
    if let Some(pings) = measurements {
        rt.remember_pings(&cfg, pings);
    }
    let mut data = describe(ctx, &cfg, &mut rt)?;
    drop(rt);
    if action == "direct" {
        let errors = lists::direct_changed(ctx);
        if !errors.is_empty() {
            data["apply_errors"] = json!(errors);
        }
    }
    Ok(data)
}

#[derive(Default)]
struct Failover {
    watched: String,
    consecutive_misses: u32,
}
impl Failover {
    fn failed_twice(&mut self, link: &str, alive: bool) -> bool {
        if self.watched != link {
            self.watched = link.to_owned();
            self.consecutive_misses = 0;
        }
        self.consecutive_misses = if alive {
            0
        } else {
            self.consecutive_misses.saturating_add(1)
        };
        self.consecutive_misses >= 2
    }
}
fn replacement(current: usize, pings: &[Option<u64>]) -> Option<usize> {
    if pings.get(current)?.is_some() {
        return None;
    }
    pings
        .iter()
        .enumerate()
        .filter_map(|(i, p)| p.map(|ms| (ms, i)))
        .min()
        .map(|(_, i)| i)
}
/// The resident owner calls this every five minutes. Never hold a lock
/// while waiting for the network, and re-check the selection before switching.
pub fn failover_tick(ctx: &Context) -> Result<()> {
    let profile = runtime(ctx);
    let cfg = Config::load(ctx)?;
    let index = cfg.servers.iter().position(|s| s == &cfg.link);
    {
        let mut rt = profile.lock();
        if !process::current(&mut rt)
            || cfg.servers.len() < 2
            || index.is_none()
            || parser::is_udp(&cfg.link)
            || parser::parse_link(&cfg.link).is_err()
        {
            rt.failover = Failover::default();
            return Ok(());
        }
    }
    let alive = parser::ping(&cfg.link).is_some();
    if !profile.lock().failover.failed_twice(&cfg.link, alive) {
        return Ok(());
    }
    let pings = parser::ping_all(&cfg.servers);
    let _guard = crate::mutation_lock().lock();
    let mut rt = profile.lock();
    let old = Config::load(ctx)?;
    if old.servers != cfg.servers || old.link != cfg.link || !process::current(&mut rt) {
        return Ok(());
    }
    let index = index.unwrap();
    let best = replacement(index, &pings);
    if pings[index].is_some() {
        rt.failover = Failover::default();
    }
    rt.remember_pings(&old, pings);
    if let Some(best) = best {
        let mut new = old.clone();
        new.link = new.servers[best].clone();
        let from = parser::summary(&old.link)?;
        let to = parser::summary(&new.link)?;
        update(ctx, &mut rt, &old, &new, Apply::Restart)?;
        rt.last_switch =
            json!({"from":from["label"],"to":to["label"],"at":jiff::Timestamp::now().as_second()});
        rt.failover = Failover::default();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn call(ctx: &Context, params: &[&str]) -> Result<Value> {
        run(
            ctx,
            &std::iter::once("proxy")
                .chain(params.iter().copied())
                .map(str::to_owned)
                .collect::<Vec<_>>(),
        )
    }
    #[test]
    fn disabled_direct_lists_are_an_explicit_choice() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::new(dir.path().into());
        assert!(!direct_decided(&ctx).unwrap());
        call(&ctx, &["link", "socks5://example.invalid:1080"]).unwrap();
        call(&ctx, &["mode", "split"]).unwrap();
        assert!(
            !direct_decided(&ctx).unwrap(),
            "Saving a server must not count as choosing direct routes"
        );
        assert!(!settle_direct_default(&ctx, "").unwrap());
        assert!(!direct_decided(&ctx).unwrap());
        write_json(&ctx.data.join("proxy.json"), &json!({"direct_lists":[]})).unwrap();
        assert!(direct_decided(&ctx).unwrap());
        assert!(!settle_direct_default(&ctx, "RU").unwrap());
        assert!(Config::load(&ctx).unwrap().direct().is_empty());
    }
    #[test]
    fn inactive_proxy_has_no_background_effects() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::new(dir.path().into());
        autostart(&ctx).unwrap();
        poll(&ctx).unwrap();
        failover_tick(&ctx).unwrap();
        assert!(!restart_if_running(&ctx).unwrap());
        assert!(pac_route(&ctx).unwrap().is_none());
        shutdown(&ctx).unwrap();
        assert!(!ctx.data.exists());
    }
    #[test]
    fn public_state_masks_credentials_and_preserves_settings() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = Context::new(dir.path().into());
        let link = "socks5://user:example-password@proxy.invalid:1080#Test";
        write_json(&ctx.data.join("proxy.json"), &json!({"custom":true})).unwrap();
        let state = call(&ctx, &["link", link]).unwrap();
        assert_eq!(state["parsed"]["label"], "Test");
        assert!(!state.to_string().contains("example-password"));
        assert!(state["link"].as_str().unwrap().starts_with("socks5://"));
        assert!(call(&ctx, &["link", "invalid"]).is_err());
        assert!(call(&ctx, &["mode", "other"]).is_err());
        ctx.show_secrets = true;
        assert_eq!(call(&ctx, &["state"]).unwrap()["link"], link);
        assert!(Config::load(&ctx).unwrap().extra.contains_key("custom"));
        assert_eq!(call(&ctx, &["link", "--clear"]).unwrap()["link"], "");
    }
    #[test]
    fn public_state_never_echoes_arbitrary_transport_data() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::new(dir.path().into());
        let profile = json!({"type":"socks","server":"one.invalid","server_port":1080,"transport":{"type":{"password":"private-test-token"}}});
        let state = call(&ctx, &["link", &profile.to_string()]).unwrap();
        assert!(!state.to_string().contains("private-test-token"));
    }
    #[test]
    fn subscriptions_are_redacted_but_server_selection_remains_visible() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::new(dir.path().into());
        let links = vec![
            "socks5://user:fakepw@one.invalid:1080#One".to_owned(),
            "socks5://user:fakepw@two.invalid:1080#Two".to_owned(),
        ];
        let cfg = Config {
            link: links[0].clone(),
            servers: links,
            subscription: "https://sub.invalid/secret".into(),
            ..Config::default()
        };
        cfg.save(&ctx).unwrap();
        let state = call(&ctx, &["server", "1"]).unwrap();
        assert_eq!(state["servers"][1]["current"], true);
        assert_eq!(state["servers"][0]["current"], false);
        assert!(!state.to_string().contains("fakepw"));
        assert!(!state.to_string().contains("sub.invalid"));
        assert!(call(&ctx, &["server", "2"]).is_err());
        assert!(call(&ctx, &["server", "-1"]).is_err());
    }
    #[test]
    fn editing_lists_and_apps_filters_names() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::new(dir.path().into());
        std::fs::create_dir(ctx.root.join("lists")).unwrap();
        std::fs::write(ctx.root.join("lists/demo.txt"), "example.com\n192.0.2.0/24").unwrap();
        let state = call(&ctx, &["lists", "../hidden", "demo", "missing"]).unwrap();
        assert_eq!(state["lists"], json!(["demo"]));
        assert_eq!(state["domains"], 1);
        assert_eq!(state["ips"], 1);
        let state = call(&ctx, &["apps", "App.exe", "app.exe", "../bad.exe"]).unwrap();
        assert_eq!(state["apps"], json!(["App.exe"]));
        assert_eq!(call(&ctx, &["mode", "split"]).unwrap()["needs_admin"], true);
        assert_eq!(call(&ctx, &["ipv6", "on"]).unwrap()["tun_ipv6"], true);
    }
    #[test]
    fn human_server_rows_and_acknowledgements_hide_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = Context::new(dir.path().into());
        ctx.show_secrets = true;
        let msg = render(&ctx, "link", &json!({"link":"secret"}));
        assert_eq!(msg, ctx.tr("cli.proxy.link_saved"));
        let row = render(
            &ctx,
            "servers",
            &json!([{"label":"A","index":1,"server":"one.invalid","protocol":"socks","ms":35,"current":true}]),
        );
        assert!(
            row.contains("one.invalid")
                && row.contains("35")
                && row.contains(&ctx.tr("cli.proxy.current"))
        );
    }
    #[test]
    fn failover_requires_two_misses_on_the_same_server_and_an_alternative() {
        let mut f = Failover::default();
        assert!(!f.failed_twice("A", false));
        assert!(!f.failed_twice("B", false));
        assert!(f.failed_twice("B", false));
        assert!(!f.failed_twice("B", true));
        assert!(!f.failed_twice("B", false));
        assert_eq!(replacement(0, &[None, None]), None);
        assert_eq!(replacement(0, &[Some(75), Some(25)]), None);
        assert_eq!(replacement(0, &[None, Some(12), Some(3)]), Some(2));
    }
}
