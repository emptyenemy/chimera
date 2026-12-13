//! Portable settings and configuration history. Public results never include
//! private backup data. Sharing uses a separate, restricted interchange format.
pub mod appearance;
mod backup;
mod render;
pub use render::render;
mod restore;
mod share;
pub(crate) use share::export_text;
mod state;
mod verified;

use crate::{Context, read_json, write_json};
use anyhow::{Result, anyhow, bail, ensure};
pub(crate) use backup::validate_text as validate_list_text;
pub use backup::{automatic, snapshot, suspend_auto};
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};

pub(crate) const STEPS: [&str; 4] = ["dns", "hosts", "strategy", "proxy"];
const WRITABLE: &[&str] = &[
    "ui_backend",
    "auto_elevate",
    "close_to_tray",
    "update_channel",
    "update_check",
    "theme",
    "lang",
    "appearance",
    "appearance_custom",
    "autotune_watch",
    "autotune_steps",
    "autotune_exclude",
];
const EXTRA: &[&str] = &[
    "ui_port",
    "tray_hint_shown",
    "dns_probe",
    "game_filter",
    "game_filter_tcp",
    "game_filter_udp",
];
const BAD: &str = "err.appearance.settings";

fn defaults() -> Value {
    json!({"interface":"ui","auto_elevate":false,"ui_backend":"native","close_to_tray":true,
        "update_channel":"stable","update_check":true,"theme":"system","lang":"auto",
        "appearance":appearance::defaults(),"appearance_custom":null,"providers_hidden":[],
        "autotune_watch":false,"autotune_steps":STEPS,"autotune_exclude":{}})
}

// A dedicated file survives atomic replacement of config.json. The file lock
// also serializes writers from independent CLI processes.
fn lock(ctx: &Context) -> Result<File> {
    std::fs::create_dir_all(&ctx.data)?;
    let path = ctx.data.join(".config.lock");
    ensure!(!path.is_symlink(), "{BAD}");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

pub fn load(ctx: &Context) -> Result<Value> {
    let mut cfg = defaults();
    let path = ctx.root.join("config.json");
    ensure!(!path.is_symlink(), "{BAD}");
    let raw = read_json(&path, json!({}))?;
    cfg.as_object_mut()
        .unwrap()
        .extend(raw.as_object().ok_or_else(|| anyhow!(BAD))?.clone());
    cfg["appearance"] = appearance::normalize_settings(&cfg["appearance"], true)?;
    cfg["appearance_custom"] = appearance::normalize_custom(&cfg["appearance_custom"], true)?;
    Ok(cfg)
}

fn normalize(key: &str, value: &Value) -> Result<Value> {
    let valid = match key {
        "auto_elevate" | "close_to_tray" | "update_check" | "autotune_watch"
        | "tray_hint_shown" => value.is_boolean(),
        "theme" => matches!(value.as_str(), Some("system" | "light" | "dark")),
        "lang" => matches!(value.as_str(), Some("ru" | "en" | "auto")),
        "ui_backend" => matches!(
            value.as_str(),
            Some("native" | "pyside6" | "pywebview" | "browser" | "headless")
        ),
        "interface" => matches!(value.as_str(), Some("ui" | "tui" | "service")),
        "update_channel" => matches!(value.as_str(), Some("stable" | "beta")),
        "ui_port" => matches!(value.as_u64(), Some(1..=65535)),
        "appearance" => return appearance::normalize_settings(value, false),
        "appearance_custom" => return appearance::normalize_custom(value, false),
        "providers_hidden" => value.as_array().is_some_and(|ids| {
            ids.len() <= 200
                && ids
                    .iter()
                    .all(|id| id.as_str().is_some_and(|s| !s.is_empty()))
        }),
        "autotune_steps" => {
            let selected = value
                .as_array()
                .ok_or_else(|| anyhow!("err.config.autotune_steps"))?;
            let result = STEPS
                .into_iter()
                .filter(|s| selected.iter().any(|id| id == s))
                .collect::<Vec<_>>();
            ensure!(
                !result.is_empty() && result.len() == selected.len(),
                "err.config.autotune_steps"
            );
            return Ok(json!(result));
        }
        "autotune_exclude" => {
            let err = "err.config.autotune_exclude";
            let mut out = json!({});
            for (step, items) in value.as_object().ok_or_else(|| anyhow!(err))? {
                ensure!(
                    matches!(step.as_str(), "strategy" | "hosts" | "dns"),
                    "{err}"
                );
                let ids = items.as_array().ok_or_else(|| anyhow!(err))?;
                ensure!(ids.len() <= 200, "{err}");
                let mut unique = vec![];
                for id in ids {
                    ensure!(
                        id.as_str()
                            .is_some_and(|s| (1..=64).contains(&s.chars().count())),
                        "{err}"
                    );
                    if !unique.contains(id) {
                        unique.push(id.clone());
                    }
                }
                if !unique.is_empty() {
                    out[step] = Value::Array(unique);
                }
            }
            return Ok(out);
        }
        "game_filter" => matches!(value.as_str(), Some("off" | "all" | "tcp" | "udp")),
        "game_filter_tcp" | "game_filter_udp" => {
            return Ok(json!(crate::winws::validate_game_range(
                value.as_str().ok_or_else(|| anyhow!(BAD))?
            )?));
        }
        "dns_probe" => {
            let host = |v: &Value| {
                v.as_str().is_some_and(|s| {
                    s.len() <= 253
                        && s.bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
                })
            };
            value.as_object().is_some_and(|m| {
                m.iter().all(|(k, v)| match k.as_str() {
                    "ad" => host(v),
                    "bypass" => v.as_array().is_some_and(|arr| arr.iter().all(host)),
                    _ => false,
                })
            })
        }
        _ => false,
    };
    ensure!(valid, "{BAD}");
    Ok(value.clone())
}

// Old releases may leave obsolete keys. Preserve them on disk during ordinary
// updates, but never let unrecognized fields enter a snapshot or API reply.
fn known_config(raw: &Value) -> Result<Value> {
    let mut cfg = defaults();
    for (key, value) in raw.as_object().ok_or_else(|| anyhow!(BAD))? {
        if cfg.get(key).is_some() || EXTRA.contains(&key.as_str()) {
            cfg[key] = normalize(key, value)?;
        }
        if key == "frontend" {
            ensure!(matches!(value.as_str(), Some("legacy" | "next")), "{BAD}");
        }
    }
    Ok(cfg)
}

fn save(ctx: &Context, before: &Value, after: &Value) -> Result<()> {
    if before != after {
        snapshot(ctx, &["config"], &[], "auto")?;
        write_json(&ctx.root.join("config.json"), after)?;
    }
    Ok(())
}

pub fn set_values(ctx: &Context, patch: &Value) -> Result<Value> {
    let _guard = lock(ctx)?;
    let before = load(ctx)?;
    let mut after = before.clone();
    for (key, value) in patch.as_object().ok_or_else(|| anyhow!(BAD))? {
        after[key] = normalize(key, value).map_err(|e| {
            anyhow!(
                ctx.tr(&e.to_string())
                    .replace("{options}", &STEPS.join(", "))
            )
        })?;
    }
    let result = known_config(&after)?;
    save(ctx, &before, &after)?;
    Ok(result)
}

#[cfg(windows)]
pub fn system_lang() -> &'static str {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    // SAFETY: GetUserDefaultUILanguage takes no pointers or preconditions.
    match unsafe { GetUserDefaultUILanguage() } & 0x3ff {
        0 | 0x19 | 0x22 | 0x23 => "ru",
        _ => "en",
    }
}

#[cfg(not(windows))]
pub fn system_lang() -> &'static str {
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(|key| std::env::var(key).ok().filter(|s| !s.is_empty()))
        .unwrap_or_default();
    match locale
        .split(['_', '-', '.'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "ru" | "uk" | "be" | "" | "c" | "posix" => "ru",
        _ => "en",
    }
}

fn catalog(ctx: &Context, lang: &str) -> Result<Value> {
    ensure!(
        matches!(lang, "ru" | "en"),
        "{}",
        ctx.tr("err.lang.unknown")
            .replace("{options}", "ru, en")
            .replace("{lang}", "?")
    );
    let mut catalog: serde_json::Map<String, Value> =
        serde_json::from_str(include_str!("../modules/locales/en.json"))?;
    if lang == "ru" {
        catalog.extend(serde_json::from_str::<serde_json::Map<String, Value>>(
            include_str!("../modules/locales/ru.json"),
        )?);
    }
    Ok(
        json!({"lang":lang,"fallback":"en","langs":["ru","en"],"catalog":catalog,"plural":{
            "ru":{"categories":["one","few","many","other"],"samples":{"one":[1,21,101],"few":[2,3,4,22,104],"many":[0,5,11,12,14,25,111],"other":[1.5]}},
            "en":{"categories":["one","other"],"samples":{"one":[1],"other":[0,2,5,21,1.5]}}
        }}),
    )
}

fn appearance_patch(ctx: &Context, text: &str, apply: bool) -> Result<Value> {
    let patch: Value = serde_json::from_str(text).map_err(|_| anyhow!(ctx.tr(BAD)))?;
    let _guard = if apply { Some(lock(ctx)?) } else { None };
    let before = load(ctx)?;
    let result = appearance::preview(ctx, &before, &patch, None)
        .map_err(|e| anyhow!(ctx.tr(&e.to_string())))?;
    if apply {
        save(ctx, &before, &appearance::merged(&before, &patch)?)?;
    }
    Ok(result)
}

pub fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    let tokens = args.iter().map(String::as_str).collect::<Vec<_>>();
    match tokens.as_slice() {
        ["config", "get"] => known_config(&load(ctx)?),
        ["config", "get", key] => {
            let cfg = known_config(&load(ctx)?)?;
            let value = cfg.get(*key).ok_or_else(|| {
                anyhow!(
                    ctx.tr("cli.err.config_missing")
                        .replace("{key}", key)
                        .replace(
                            "{options}",
                            &cfg.as_object()
                                .unwrap()
                                .keys()
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                )
            })?;
            Ok(json!({"key":key,"value":value}))
        }
        ["config", "set", key, value] => {
            ensure!(
                WRITABLE.contains(key),
                "{}",
                ctx.tr("cli.err.config_forbidden").replace("{key}", key)
            );
            let parsed: Value = serde_json::from_str(value).unwrap_or_else(|_| json!(value));
            set_values(ctx, &json!({(*key):parsed}))
        }
        ["lang", "set", lang] => set_values(ctx, &json!({"lang":lang})),
        ["lang", "show"] => Ok(
            json!({"setting":load(ctx)?["lang"],"lang":ctx.lang,"system":system_lang(),"available":["ru","en"]}),
        ),
        ["lang", "catalog"] => catalog(ctx, &ctx.lang),
        ["lang", "catalog", lang] => catalog(ctx, lang),
        ["config", "appearance"] => appearance::state(ctx, &load(ctx)?, None),
        ["config", "appearance-preview", patch] => appearance_patch(ctx, patch, false),
        ["config", "appearance-apply", patch] => appearance_patch(ctx, patch, true),
        ["config", "appearance-refresh"] => {
            let mut res = appearance::refresh_catalog(ctx);
            res["state"] = appearance::state(ctx, &load(ctx)?, None)?;
            Ok(res)
        }
        ["config", "export" | "import-preview" | "import", ..] => share::run(ctx, args),
        ["config", "backup"] => backup::manual(ctx),
        ["config", "backups"] => backup::list(ctx),
        ["config", "verify", values @ ..] => verified::create(ctx, values),
        ["config", "verified"] => Ok(verified::state(ctx)),
        ["config", "compare", left, right] => Ok(restore::compare(ctx, left, right)),
        ["config", "restore-preview", id] => Ok(restore::preview(ctx, id)),
        ["config", "restore", id] => Ok(restore::restore(ctx, id, false)),
        ["config", "restore", id, "--confirm"] | ["config", "restore", "--confirm", id] => {
            Ok(restore::restore(ctx, id, true))
        }
        _ => bail!("{}", ctx.tr(BAD)),
    }
}

#[cfg(test)]
mod tests;
