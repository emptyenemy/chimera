//! Shared presentation adapter. A remote browser is never a privileged CLI peer.
use super::{commands, legacy};
use crate::{Context, diagnostics};
use anyhow::{Context as _, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub method: String,
    #[serde(default)]
    pub args: Vec<Value>,
    #[serde(default)]
    pub lang: Option<String>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    Local,
    View,
    Control,
}

pub(crate) fn reply(base: &Context, call: Request, access: Access) -> Value {
    let mut ctx = base.clone();
    ctx.show_secrets = access == Access::Local;
    if let Some("ru" | "en") = call.lang.as_deref() {
        ctx.lang = call.lang.unwrap();
    }
    let result = dispatch(&ctx, &call.method, call.args, access);
    match result {
        Ok(mut data) => {
            if access != Access::Local {
                sanitize(&mut data);
            }
            json!({"ok":true,"data":data})
        }
        Err(e) => json!({"ok":false,"error":diagnostics::mask(&ctx.tr(&e.to_string()))}),
    }
}
fn sanitize(value: &mut Value) {
    match value {
        Value::Object(obj) => {
            for key in [
                "link",
                "subscription",
                "secret",
                "token",
                "password",
                "auth",
                "private_key",
                "window_pids",
            ] {
                if let Some(item) = obj.get_mut(key) {
                    *item = Value::Null;
                }
            }
            for item in obj.values_mut() {
                sanitize(item);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(sanitize),
        _ => (),
    }
}
fn permit(method: &str, access: Access) -> bool {
    access == Access::Local
        || matches!(
            method,
            "app_info"
                | "hub_snapshot"
                | "hub_refresh"
                | "hub_watch"
                | "lang_get"
                | "i18n_get"
                | "appearance_state"
                | "config_read"
                | "lists_all"
                | "lists_find"
                | "lists_index"
                | "lists_read"
                | "winws_state"
                | "winws_strategy_get"
                | "filters_state"
                | "tg_state"
                | "tg_stats"
                | "hosts_state"
                | "hosts_overview"
                | "dns_status"
                | "dns_state"
                | "proxy_state"
                | "providers_list"
                | "autotune_state"
                | "autotune_catalog"
                | "autotune_methods"
                | "trial_state"
                | "components_state"
                | "selfupdate_state"
                | "upstream_versions"
        )
        || (access == Access::Control
            && matches!(
                method,
                "winws_start"
                    | "winws_stop"
                    | "proxy_start"
                    | "proxy_stop"
                    | "tg_start"
                    | "tg_stop"
                    | "hosts_set_enabled"
                    | "winws_set_lists"
                    | "proxy_set_lists"
                    | "proxy_set_direct_lists"
                    | "lists_save"
                    | "lists_create"
                    | "lists_import_service"
                    | "lists_rename"
                    | "trial_confirm"
                    | "trial_revert"
                    | "autotune_cancel"
                    | "autotune_revert"
                    | "autotune_keep"
                    | "panic_all"
            ))
}
const SOURCES: &[(&str, &str)] = &[
    ("winws", "winws_state"),
    ("proxy", "proxy_state"),
    ("tg", "tg_state"),
    ("hosts", "hosts_state"),
    ("filters", "filters_state"),
    ("tgStats", "tg_stats"),
    ("dns", "dns_state"),
    ("dnsStatus", "dns_status"),
    ("selfupdate", "selfupdate_state"),
    ("components", "components_state"),
    ("trial", "trial_state"),
    ("autotune", "autotune_state"),
];
fn snapshot(ctx: &Context, keys: Option<&Value>, access: Access) -> Result<Value> {
    let mut data = json!({});
    for &(key, method) in SOURCES {
        let needed = match keys {
            Some(keys) => keys.as_array().is_some_and(|k| k.iter().any(|j| j == key)),
            None => !matches!(key, "filters" | "tgStats" | "dns"),
        };
        if !needed {
            continue;
        }
        match dispatch(ctx, method, vec![], access) {
            Ok(value) => data[key] = value,
            Err(e) => data["_errors"][key] = json!(diagnostics::mask(&e.to_string())),
        }
    }
    Ok(data)
}
fn run(ctx: &Context, words: &[&str]) -> Result<Value> {
    ctx.run(&words.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}
fn dispatch(ctx: &Context, method: &str, mut args: Vec<Value>, access: Access) -> Result<Value> {
    ensure!(
        permit(method, access),
        if ctx.lang == "ru" {
            "Это действие доступно только на компьютере с Chimera"
        } else {
            "This action requires the host computer"
        }
    );
    ensure!(method.len() <= 80 && args.len() <= 24, "Invalid request");
    match method {
        "hub_snapshot" => return snapshot(ctx, None, access),
        "hub_refresh" => return snapshot(ctx, args.first(), access),
        "hub_watch" => return Ok(Value::Null),
        "app_info" => {
            let mut app = if crate::host::remote_desktop() {
                run(ctx, &["status"])?["app"].take()
            } else {
                diagnostics::app_info(ctx)
            };
            app["ui_backends"] = json!(["tauri"]);
            app["flavor"] = json!("tauri");
            app["remote"] = json!(access != Access::Local);
            app["read_only"] = json!(access == Access::View);
            return Ok(app);
        }
        "lang_get" => {
            let mut result = run(ctx, &["lang", "show"])?;
            if let Some(lang @ ("ru" | "en")) = result["setting"].as_str() {
                result["lang"] = json!(lang);
            }
            return Ok(result);
        }
        "dns_status" => return Ok(json!({"active":crate::dns::active_adapters(ctx)?})),
        "lists_index" => return crate::lists::list_index(ctx),
        "autostart_get" => return run(ctx, &["autostart", "state"]),
        "autostart_set" if args.len() == 1 => {
            return run(
                ctx,
                &[
                    "autostart",
                    "set",
                    if args[0].as_bool().context("Expected boolean")? {
                        "on"
                    } else {
                        "off"
                    },
                ],
            );
        }
        "discord_clear_cache" => return run(ctx, &["discord", "clear-cache"]),
        "appearance_state" => {
            return crate::config::appearance::state(
                ctx,
                &crate::config::load(ctx)?,
                args.first().and_then(Value::as_str),
            );
        }
        "upstream_check_updates" => args.clear(),
        "providers_add" | "providers_update" | "dns_add_provider" => {
            let idx = if method == "providers_update" { 2 } else { 1 };
            if let Some(value) = args.get_mut(idx)
                && let Some(entries) = value.as_array()
            {
                *value = json!(
                    entries
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(",")
                );
            }
        }
        "block_check_start" | "chebur_check_start" => {
            let list = args
                .first()
                .and_then(Value::as_str)
                .context("Expected list name")?;
            let scope = if method == "block_check_start" {
                "local"
            } else {
                "registry"
            };
            let result = run(ctx, &["check", "list", list, "--only", scope])?;
            let rows = result["results"].as_array().context("No check results")?;
            let targets = rows.iter().map(|v| &v["domain"]).collect::<Vec<_>>();
            let results = rows
                .iter()
                .map(|row| {
                    let mut v = row[scope].clone();
                    if v.is_object() {
                        v["target"] = row["domain"].clone();
                        if v["error"].is_string() {
                            v["status"] = json!("error");
                            v["reason"] = v["error"].take();
                        }
                    }
                    v
                })
                .collect::<Vec<_>>();
            return Ok(json!({"total":targets.len(),"targets":targets,"results":results}));
        }
        "open_url" | "tg_open_link" | "app_elevate" => {
            bail!("This operation requires the local desktop")
        }
        _ => (),
    }
    let mut result = legacy::dispatch(ctx, json!({"method":method,"args":args}))?;
    if access != Access::Local {
        commands::redact(ctx, &mut result);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request(ctx: &Context, method: &str, args: Value, access: Access) -> Value {
        reply(
            ctx,
            serde_json::from_value(json!({"method":method,"args":args})).unwrap(),
            access,
        )
    }
    #[test]
    fn local_settings_and_unicode_lists_round_trip() -> Result<()> {
        let d = tempfile::tempdir()?;
        let ctx = Context::new(d.path().into());
        std::fs::create_dir_all(&ctx.data)?;
        for (method, args) in [
            ("i18n_get", json!(["ru"])),
            ("appearance_state", json!([])),
            ("config_set", json!(["theme", "dark"])),
            ("lists_save", json!(["sample", "пример.рф\n"])),
        ] {
            let result = request(&ctx, method, args, Access::Local);
            assert_eq!(result["ok"], true, "{method} {}", result["error"]);
        }
        assert_eq!(
            request(&ctx, "lists_read", json!(["sample"]), Access::View)["data"],
            "пример.рф\n"
        );
        assert_eq!(
            request(&ctx, "config_read", json!([]), Access::Local)["data"]["theme"],
            "dark"
        );
        Ok(())
    }
    #[test]
    fn list_probe_keeps_target_on_errors() -> Result<()> {
        let d = tempfile::tempdir()?;
        let ctx = Context::new(d.path().into());
        crate::atomic_write(&ctx.root.join("lists/sample.txt"), b"192.0.2.0/24\n")?;
        let v = request(
            &ctx,
            "block_check_start",
            json!(["sample", "request"]),
            Access::Local,
        );
        assert_eq!(v["ok"], true, "{v}");
        assert!(v["data"]["targets"][0].is_string(), "{v}");
        assert_eq!(v["data"]["results"][0]["target"], v["data"]["targets"][0]);
        Ok(())
    }
    #[test]
    fn browser_cannot_acquire_native_capabilities_or_leak_tokens() -> Result<()> {
        let d = tempfile::tempdir()?;
        let ctx = Context::new(d.path().into());
        for method in [
            "open_url",
            "config_export",
            "config_import_apply",
            "config_set",
            "proxy_set_link",
            "lan_start",
            "tg_open_link",
            "app_elevate",
            "__command",
            "autostart_set",
            "upstream_update",
            "winws_strategy_save",
            "components_install",
        ] {
            assert_eq!(
                request(&ctx, method, json!([]), Access::Control)["ok"],
                false,
                "{method}"
            );
        }
        assert!(!permit("lists_save", Access::View));
        assert!(permit("lists_save", Access::Control));
        let mut sample = json!({"secret":"demo","rows":[{"link":"demo","token":"demo"}]});
        sanitize(&mut sample);
        assert!(!sample.to_string().contains("demo"));
        assert!(!ctx.data.exists());
        Ok(())
    }
}
