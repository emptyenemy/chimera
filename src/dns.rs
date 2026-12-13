//! DNS commands shared by the resident service, CLI and native UI. Trials and
//! DNS cache samples stay in the resident process, isolated by data directory.
#[cfg(target_os = "linux")]
#[path = "dns/linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "dns/windows.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "dns/macos.rs"]
mod platform;
#[cfg(target_os = "macos")]
pub(crate) use platform::primary_service;
mod probe;
mod record;

use crate::{Context, providers, read_json, write_json};
use anyhow::{Context as _, Result, bail, ensure};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::net::IpAddr;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
pub(crate) fn output(program: &str, args: &[&str]) -> Result<String> {
    command_output(Command::new(program).args(args))
}

fn command_output(cmd: &mut Command) -> Result<String> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Cannot launch {program}"))?;
    let read = |mut pipe: Box<dyn Read + Send>| {
        thread::spawn(move || -> std::io::Result<Vec<u8>> {
            let mut bytes = vec![];
            pipe.read_to_end(&mut bytes)?;
            Ok(bytes)
        })
    };
    let stdout = read(Box::new(child.stdout.take().unwrap()));
    let stderr = read(Box::new(child.stderr.take().unwrap()));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if start.elapsed() < Duration::from_secs(20) => {
                thread::sleep(Duration::from_millis(20))
            }
            other => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(other
                    .err()
                    .map(anyhow::Error::from)
                    .unwrap_or_else(|| anyhow::anyhow!("{program} timed out")));
            }
        }
    };
    let stdout = stdout
        .join()
        .map_err(|_| anyhow::anyhow!("Cannot read stdout"))??;
    let stderr = stderr
        .join()
        .map_err(|_| anyhow::anyhow!("Cannot read stderr"))??;
    if !status?.success() {
        // PowerShell diagnostics can echo a command containing a private DoH URL.
        if cfg!(windows) {
            bail!("Windows DNS operation failed");
        }
        bail!("{program}: {}", String::from_utf8_lossy(&stderr).trim());
    }
    Ok(String::from_utf8(stdout)?.trim().to_owned())
}

pub fn adapters() -> Result<Vec<Value>> {
    let mut adapters = platform::adapters()?;
    adapters.sort_by(|a, b| {
        let rank = |v: &Value| (v["status"] != "Up", v["physical"] != true);
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
    });
    Ok(adapters)
}

pub fn changed_adapters(ctx: &Context) -> Result<Vec<u32>> {
    let path = ctx.data.join("dns_changed.json");
    ensure!(!path.is_symlink(), "Invalid DNS state path");
    let values = read_json(&path, json!([]))?;
    let indices: BTreeSet<_> = values
        .as_array()
        .context("Invalid DNS state")?
        .iter()
        .filter_map(|item| u32::try_from(item.as_u64()?).ok())
        .filter(|i| *i > 0)
        .collect();
    Ok(indices.into_iter().collect())
}

pub fn active_adapters(ctx: &Context) -> Result<Vec<u32>> {
    let changed = changed_adapters(ctx)?;
    if changed.is_empty() {
        return Ok(vec![]);
    }
    Ok(adapters()?
        .iter()
        .filter_map(|item| {
            let index = u32::try_from(item["index"].as_u64()?).ok()?;
            if !changed.contains(&index) || item["dns"].as_array()?.is_empty() {
                return None;
            }
            #[cfg(any(windows, target_os = "macos"))]
            if snapshot(index).is_ok_and(|s| s["static"] == false) {
                return None;
            }
            Some(index)
        })
        .collect())
}

fn remember(ctx: &Context, index: u32, changed: bool) -> Result<()> {
    let mut indices = changed_adapters(ctx)?;
    indices.retain(|i| *i != index);
    if changed {
        indices.push(index);
        indices.sort_unstable();
    }
    write_json(&ctx.data.join("dns_changed.json"), &json!(indices))
}

pub fn snapshot(index: u32) -> Result<Value> {
    platform::snapshot(index)
}

fn addresses(provider: &Value) -> Result<Vec<IpAddr>> {
    ["servers", "ipv6"]
        .iter()
        .flat_map(|key| provider[key].as_array().into_iter().flatten())
        .map(|s| {
            Ok(s.as_str()
                .context("Invalid DNS server")?
                .parse::<IpAddr>()?)
        })
        .collect()
}

trait Backend {
    fn capture(&self, index: u32) -> Result<Value>;
    fn apply(&self, index: u32, before: &Value, ips: &[IpAddr], doh: &str) -> Result<bool>;
    fn reset(&self, index: u32, before: &Value) -> Result<()>;
    fn restore(&self, index: u32, previous: &Value) -> Result<()>;
}
struct System;
impl Backend for System {
    fn capture(&self, index: u32) -> Result<Value> {
        snapshot(index)
    }
    fn apply(&self, index: u32, before: &Value, ips: &[IpAddr], doh: &str) -> Result<bool> {
        platform::set(index, before, ips, doh)
    }
    fn reset(&self, index: u32, before: &Value) -> Result<()> {
        platform::reset(index, before)
    }
    fn restore(&self, index: u32, previous: &Value) -> Result<()> {
        platform::restore(index, previous)
    }
}

struct Trial {
    adapter: u32,
    provider: String,
    deadline: f64,
    expires: Instant,
    previous: Value,
    was_ours: bool,
}

impl Trial {
    fn public(&self, now: Instant) -> Value {
        let left = self
            .expires
            .saturating_duration_since(now)
            .as_secs_f64()
            .round() as u64;
        json!({"adapter":self.adapter,"provider":self.provider,"deadline":self.deadline,
            "seconds_left":left,"previous":self.previous})
    }
}

#[derive(Default)]
struct Runtime {
    pending: Vec<Trial>,
}

impl Runtime {
    fn clear(&mut self, index: u32) {
        self.pending.retain(|t| t.adapter != index);
    }

    // If state cannot be committed, restore the immediately preceding snapshot.
    // The original trial remains armed until the entire replacement succeeds.
    fn apply(
        &mut self,
        backend: &impl Backend,
        ctx: &Context,
        index: u32,
        mut provider: Value,
        seconds: Option<i64>,
    ) -> Result<Value> {
        let ips = addresses(&provider)?;
        ensure!(
            !ips.is_empty(),
            "{}",
            ctx.tr("err.dns_jumper.manager.the_provider_has_no_ip_servers_to_use_for_system")
        );
        let doh = provider["doh"].as_str().unwrap_or("");
        let before = backend.capture(index)?;
        let current = self.pending.iter().find(|t| t.adapter == index);
        let mut was_ours = changed_adapters(ctx)?.contains(&index);
        let mut previous = before.clone();
        if let Some(trial) = current {
            ensure!(
                trial.previous["profile"] == before["profile"]
                    && trial.previous["guid"] == before["guid"],
                "Network adapter or connection changed during the DNS trial"
            );
            previous = trial.previous.clone();
            was_ours = trial.was_ours;
        }
        let encrypted = backend.apply(index, &before, &ips, doh)?;
        if let Err(failure) = remember(ctx, index, true) {
            backend
                .restore(index, &before)
                .with_context(|| format!("DNS tracking failed ({failure}); rollback failed"))?;
            return Err(failure);
        }
        self.clear(index);
        provider["encrypted"] = json!(encrypted);
        if let Some(seconds) = seconds {
            let duration = Duration::from_secs(seconds.clamp(5, 120) as u64);
            let now = Instant::now();
            let trial = Trial {
                adapter: index,
                provider: provider["id"].as_str().unwrap_or_default().into(),
                previous,
                was_ours,
                expires: now + duration,
                deadline: (SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    + duration)
                    .as_secs_f64(),
            };
            provider["trial"] = trial.public(now);
            self.pending.push(trial);
        }
        providers::redact(ctx, &mut provider);
        Ok(provider)
    }

    fn reset(&mut self, backend: &impl Backend, ctx: &Context, index: u32) -> Result<()> {
        let before = backend.capture(index)?;
        backend.reset(index, &before)?;
        self.clear(index);
        remember(ctx, index, false)
    }

    fn confirm(&mut self, which: Option<u32>) -> Value {
        let mut confirmed = vec![];
        self.pending.retain(|trial| {
            if which.is_none_or(|i| i == trial.adapter) {
                confirmed.push(trial.adapter);
                false
            } else {
                true
            }
        });
        json!({"confirmed":confirmed})
    }

    fn revert(
        &mut self,
        backend: &impl Backend,
        ctx: &Context,
        which: Option<u32>,
        due: Option<Instant>,
    ) -> Result<Value> {
        let mut reverted = vec![];
        let mut errors = vec![];
        self.pending.retain(|trial| {
            let index = trial.adapter;
            if which.is_some_and(|i| i != index) || due.is_some_and(|now| now < trial.expires) {
                return true;
            }
            // Keep a failed trial pending so the next timer tick can retry it.
            if let Err(e) = backend
                .restore(index, &trial.previous)
                .and_then(|_| remember(ctx, index, trial.was_ours))
            {
                errors.push(format!("{index}: {e}"));
                true
            } else {
                reverted.push(index);
                false
            }
        });
        ensure!(errors.is_empty(), "DNS rollback: {}", errors.join(", "));
        Ok(json!({"reverted":reverted}))
    }
}

static RUNTIME: Mutex<BTreeMap<PathBuf, Runtime>> = Mutex::new(BTreeMap::new());
static RECORDINGS: Mutex<BTreeMap<PathBuf, Option<record::Recording>>> =
    Mutex::new(BTreeMap::new());

pub fn restore_adapter(ctx: &Context, index: u32, previous: &Value, was_ours: bool) -> Result<()> {
    let mut runtimes = RUNTIME.lock();
    System.restore(index, previous)?;
    if let Some(runtime) = runtimes.get_mut(&ctx.data) {
        runtime.clear(index);
    }
    remember(ctx, index, was_ours)
}
pub fn trials(ctx: &Context) -> Result<Vec<Value>> {
    let now = Instant::now();
    Ok(RUNTIME
        .lock()
        .get(&ctx.data)
        .into_iter()
        .flat_map(|s| s.pending.iter())
        .map(|trial| trial.public(now))
        .collect())
}
pub fn poll(ctx: &Context) -> Result<()> {
    if let Some(state) = RUNTIME.lock().get_mut(&ctx.data) {
        state.revert(&System, ctx, None, Some(Instant::now()))?;
    }
    Ok(())
}
pub fn shutdown(ctx: &Context) -> Result<()> {
    RECORDINGS.lock().remove(&ctx.data);
    let mut runtimes = RUNTIME.lock();
    if let Some(state) = runtimes.get_mut(&ctx.data) {
        state.revert(&System, ctx, None, None)?;
    }
    runtimes.remove(&ctx.data);
    Ok(())
}

fn adapter(raw: &str) -> Result<u32> {
    let index = raw
        .parse::<u32>()
        .context("Invalid network interface index")?;
    ensure!(index != 0, "Invalid network interface index");
    Ok(index)
}

fn apply_args(args: &[String], trial: bool) -> Result<(u32, &str, Option<i64>)> {
    let mut positional = vec![];
    let mut seconds = trial.then_some(15);
    let mut iter = args.iter();
    while let Some(word) = iter.next() {
        if trial && word == "--seconds" {
            seconds = Some(iter.next().context("Missing --seconds value")?.parse()?);
        } else if trial && let Some(n) = word.strip_prefix("--seconds=") {
            seconds = Some(n.parse()?);
        } else {
            ensure!(!word.starts_with("--"), "Unexpected DNS option");
            positional.push(word.as_str());
        }
    }
    ensure!(
        positional.len() == 2,
        "Expected an adapter index and a provider ID"
    );
    Ok((adapter(positional[0])?, positional[1], seconds))
}

pub fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    let [group, action, rest @ ..] = args else {
        bail!("Expected a DNS command")
    };
    ensure!(group == "dns", "Expected a DNS command");
    match action.as_str() {
        "state" if rest.is_empty() => {
            let trials = trials(ctx)?;
            let mut providers = providers::visible_dns(ctx)?;
            for item in &mut providers {
                providers::redact(ctx, item);
            }
            Ok(
                json!({"adapters":adapters()?,"providers":providers,"trial":trials.last(),"trials":trials}),
            )
        }
        "ping" if rest.len() <= 1 => probe::ping(ctx, rest.first().map(String::as_str)),
        "probe" if rest.len() == 1 => probe::run(ctx, &rest[0]),
        "probe-config" => probe::configure(ctx, rest),
        "provider-add" | "provider-delete" => providers::run(ctx, args),
        "set" | "trial" => {
            let (idx, id, seconds) = apply_args(rest, action == "trial")?;
            let provider = providers::get(ctx, id)?;
            RUNTIME
                .lock()
                .entry(ctx.data.clone())
                .or_default()
                .apply(&System, ctx, idx, provider, seconds)
        }
        "reset" if rest.len() == 1 => {
            let idx = adapter(&rest[0])?;
            RUNTIME
                .lock()
                .entry(ctx.data.clone())
                .or_default()
                .reset(&System, ctx, idx)?;
            Ok(Value::Null)
        }
        "trial-confirm" | "trial-revert" if rest.len() <= 1 => {
            let index = rest.first().map(|s| adapter(s)).transpose()?;
            let mut states = RUNTIME.lock();
            let runtime = states.entry(ctx.data.clone()).or_default();
            if action == "trial-confirm" {
                runtime.revert(&System, ctx, index, Some(Instant::now()))?;
                Ok(runtime.confirm(index))
            } else {
                runtime.revert(&System, ctx, index, None)
            }
        }
        "record-start" if rest.is_empty() => {
            record::Recording::start(RECORDINGS.lock().entry(ctx.data.clone()).or_default(), true)
        }
        "record-stop" if rest.is_empty() => {
            record::Recording::stop(ctx, RECORDINGS.lock().entry(ctx.data.clone()).or_default())
        }
        _ => bail!("Invalid DNS command or arguments"),
    }
}

#[cfg(test)]
mod tests;
