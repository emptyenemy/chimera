//! A single pinned full snapshot. Never replace the pointer on a partial
//! success, timeout, or change of the configuration being checked.
use super::{
    backup::{self, BAD, Snapshot},
    restore,
};
use crate::Context;
use anyhow::{Result, anyhow, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::{LazyLock, mpsc};
use std::time::{Duration, Instant};
use std::{fs, thread};

const MARKER: &str = "verified.json";
static DOMAIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$").unwrap()
});

fn names(args: &[&str]) -> Result<Vec<String>> {
    let mut out = vec![];
    for (index, domain) in args.iter().flat_map(|arg| arg.split(',')).enumerate() {
        let name = domain.trim().to_ascii_lowercase();
        ensure!(
            index < 6 && name.len() <= 253 && DOMAIN.is_match(&name),
            "err.verified.domains"
        );
        if !out.contains(&name) {
            out.push(name);
        }
    }
    ensure!(!out.is_empty(), "err.verified.domains");
    Ok(out)
}

fn read(ctx: &Context) -> Result<Option<Value>> {
    let path = backup::base(ctx)?.join(MARKER);
    ensure!(!backup::link(&path), "{BAD}");
    if !path.try_exists()? {
        return Ok(None);
    }
    ensure!(path.metadata()?.len() <= 16384, "{BAD}");
    let marker: Value = serde_json::from_slice(&backup::bounded_read(&path)?)?;
    let id = marker["id"].as_str().ok_or_else(|| anyhow!(BAD))?;
    let hash = marker["manifest_sha256"]
        .as_str()
        .ok_or_else(|| anyhow!(BAD))?;
    ensure!(
        marker["schema"] == 1
            && backup::valid_id(id)
            && backup::kind(id) == "manual"
            && hash.len() == 64
            && hash.bytes().all(|c| c.is_ascii_hexdigit()),
        "{BAD}"
    );
    marker["checked_at"]
        .as_str()
        .ok_or_else(|| anyhow!(BAD))?
        .parse::<jiff::Timestamp>()?;
    let checks = marker["checks"].as_array().ok_or_else(|| anyhow!(BAD))?;
    let mut seen = BTreeSet::new();
    ensure!((1..=6).contains(&checks.len()), "{BAD}");
    for check in checks {
        let d = check["domain"].as_str().ok_or_else(|| anyhow!(BAD))?;
        ensure!(
            check.as_object().is_some_and(|o| o.len() == 2)
                && check["status"] == "ok"
                && d.len() <= 253
                && DOMAIN.is_match(d)
                && seen.insert(d),
            "{BAD}"
        );
    }
    Ok(Some(marker))
}

pub(super) fn pinned(ctx: &Context) -> Option<String> {
    Some(read(ctx).ok()??["id"].as_str()?.to_owned())
}
fn manifest(ctx: &Context, id: &str) -> Result<String> {
    let path = backup::base(ctx)?.join(id).join("manifest.json");
    Ok(backup::digest(&backup::bounded_read(&path)?))
}
fn public_marker(marker: &Value) -> Value {
    json!({"id":marker["id"],"checked_at":marker["checked_at"],"checks":marker["checks"]})
}
fn checked(ctx: &Context) -> Result<Value> {
    let Some(marker) = read(ctx)? else {
        return Ok(Value::Null);
    };
    let id = marker["id"].as_str().ok_or_else(|| anyhow!(BAD))?;
    ensure!(
        backup::load(ctx, id)?.complete && manifest(ctx, id)? == marker["manifest_sha256"],
        "{BAD}"
    );
    Ok(public_marker(&marker))
}
pub(super) fn state(ctx: &Context) -> Value {
    match checked(ctx) {
        Ok(backup) => json!({"backup":backup,"error":null}),
        Err(_) => json!({"backup":null,"error":ctx.tr("err.verified.invalid")}),
    }
}

fn probes(ctx: &Context, names: &[String]) -> Vec<Value> {
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut out = names
        .iter()
        .map(|name| json!({"domain":name,"status":"timeout"}))
        .collect::<Vec<_>>();
    let (tx, rx) = mpsc::channel();
    for (i, name) in names.iter().enumerate() {
        let ctx = ctx.clone();
        let domain = name.clone();
        let send = tx.clone();
        let spawn = thread::Builder::new()
            .name("config-verify".into())
            .spawn(move || {
                let result = crate::check::reach(&ctx, &domain).unwrap_or_default();
                let status = result["status"]
                    .as_str()
                    .filter(|s| {
                        matches!(
                            *s,
                            "ok" | "challenge" | "denied" | "blocked" | "dns" | "timeout"
                        )
                    })
                    .unwrap_or("error");
                let _ = send.send((i, status.to_owned()));
            });
        if spawn.is_err() {
            out[i]["status"] = json!("error");
        }
    }
    drop(tx);
    while let Ok((i, status)) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        out[i]["status"] = json!(status);
    }
    out
}

fn runtime(ctx: &Context) -> Result<Value> {
    #[cfg(windows)]
    let path = std::path::PathBuf::from(
        std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()),
    )
    .join(r"System32\drivers\etc\hosts");
    #[cfg(not(windows))]
    let path = std::path::PathBuf::from("/etc/hosts");
    let hosts = if path.try_exists()? {
        Some(backup::digest(&fs::read(path)?))
    } else {
        None
    };
    let mut modules = vec![];
    for group in ["proxy", "winws"] {
        let state = ctx.run(&[group.into(), "state".into()])?;
        ensure!(state["external"] != true, "{BAD}");
        modules.push(
            json!({"running":state["running"],"current":state["current"],"mode":state["mode"]}),
        );
    }
    Ok(json!({"hosts":hosts,"modules":modules}))
}

fn pin(ctx: &Context, before: &Snapshot, checks: &[Value]) -> Result<Value> {
    let saved = backup::publish(ctx, before, "manual")?;
    let marker = json!({"schema":1,"id":saved.id,"checks":checks,"checked_at":format!("{:.0}",jiff::Timestamp::now()),
        "manifest_sha256":manifest(ctx,&saved.id)?});
    let path = backup::base(ctx)?.join(MARKER);
    ensure!(!backup::link(&path), "{BAD}");
    backup::private_write(&path, &serde_json::to_vec(&marker)?)?;
    let _ = backup::prune(ctx);
    Ok(public_marker(&marker))
}

pub(super) fn verify_with(
    ctx: &Context,
    names: &[String],
    inspect: impl Fn() -> Result<Value>,
    check: impl FnOnce(&[String]) -> Vec<Value>,
) -> Result<Value> {
    let mut before = backup::full(ctx)?;
    restore::validate(ctx, &mut before)?;
    let context = inspect()?;
    let checks = check(names);
    let error = if checks.len() != names.len()
        || checks
            .iter()
            .zip(names)
            .any(|(v, n)| v["domain"] != *n || v["status"] != "ok")
    {
        "err.verified.checks"
    } else if backup::full(ctx)? != before || inspect()? != context {
        "err.verified.changed"
    } else {
        let saved = pin(ctx, &before, &checks).map_err(|_| anyhow!(ctx.tr("err.verified.save")))?;
        return Ok(json!({"saved":true,"checks":checks,"backup":saved,"error":null}));
    };
    Ok(json!({"saved":false,"checks":checks,"backup":null,"error":ctx.tr(error)}))
}

pub(super) fn create(ctx: &Context, args: &[&str]) -> Result<Value> {
    let names = names(args).map_err(|_| anyhow!(ctx.tr("err.verified.domains")))?;
    ensure!(
        !crate::trial::busy(ctx) && crate::dns::trials(ctx)?.is_empty(),
        "{}",
        ctx.tr("err.trial.busy")
    );
    verify_with(ctx, &names, || runtime(ctx), |domains| probes(ctx, domains))
}
