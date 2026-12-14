//! Human-readable summaries for commands whose API returns detailed state.
//! Use explicit fields here so private settings cannot become visible by default.
use crate::{Context, diagnostics};
use serde_json::Value;

fn rows(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn text(value: &Value) -> &str {
    value.as_str().filter(|s| !s.is_empty()).unwrap_or("—")
}
fn names(v: &Value) -> String {
    let list = rows(v)
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    if list.is_empty() { "—".into() } else { list }
}

pub(super) fn render(ctx: &Context, group: &str, action: &str, v: &Value) -> String {
    let tr = |ru: &'static str, en: &'static str| if ctx.lang == "en" { en } else { ru };
    let mut lines = vec![];
    match (group, action) {
        ("winws", _) => winws(ctx, action, v, &mut lines),
        ("tg", _) => telegram(ctx, action, v, &mut lines),
        ("dns", _) => dns(ctx, action, v, &mut lines),
        ("providers", "list") => {
            for provider in rows(v) {
                let label = if provider["hidden"] == true {
                    tr("скрыт", "hidden")
                } else {
                    text(&provider["kind"])
                };
                lines.push(format!(
                    "{:<16}  {label:<8}  {}",
                    text(&provider["id"]),
                    text(&provider["name"])
                ));
            }
            if lines.is_empty() {
                return tr("Нет провайдеров.", "No providers.").into();
            }
        }
        ("trial", _) => {
            let t = if v["active"].is_object() {
                &v["active"]
            } else {
                &v["last"]
            };
            if t.is_null() {
                return tr("Нет активных проб.", "No active trials.").into();
            }
            lines.push(format!(
                "{} · {} · {}",
                text(&t["kind"]),
                text(&t["target"]),
                text(&t["phase"])
            ));
            if let Some(id) = v["active"]["id"].as_str() {
                lines.push(format!(
                    "{}  {} {}\n  chimera trial confirm {id}\n  chimera trial revert {id}",
                    tr("Осталось", "Remaining"),
                    t["seconds_left"],
                    tr("с", "s")
                ));
            }
            if let Some(err) = t["error"].as_str() {
                lines.push(diagnostics::mask(&ctx.tr(err)))
            }
        }
        _ => {
            if let Some(id) = v["id"].as_str() {
                lines.push(format!("{}  {id}", ctx.tr("cli.done")))
            }
        }
    }
    for key in ["error", "apply_error"] {
        if let Some(e) = v[key].as_str().filter(|s| !s.is_empty()) {
            lines.push(diagnostics::mask(&ctx.tr(e)))
        }
    }
    if lines.is_empty() {
        ctx.tr("cli.done")
    } else {
        lines.join("\n")
    }
}

fn running(ctx: &Context, v: &Value) -> String {
    ctx.tr(if v["running"] == true {
        "cli.status.running"
    } else {
        "cli.status.stopped"
    })
}
fn yes(ctx: &Context, v: &Value) -> &'static str {
    match v.as_bool() {
        Some(true) if ctx.lang == "en" => "yes",
        Some(true) => "да",
        Some(false) if ctx.lang == "en" => "no",
        Some(false) => "нет",
        None => "—",
    }
}
fn winws(ctx: &Context, action: &str, v: &Value, lines: &mut Vec<String>) {
    let tr = |ru: &'static str, en: &'static str| if ctx.lang == "en" { en } else { ru };
    let running = running(ctx, v);
    match action {
        "strategies" => {
            for item in rows(v) {
                let mark = if item["runnable"] == false {
                    "×"
                } else if item["custom"] == true {
                    "*"
                } else {
                    " "
                };
                lines.push(format!(
                    "{mark} {:<22}  {}",
                    text(&item["id"]),
                    text(&item["name"])
                ));
            }
            if lines.is_empty() {
                lines.push(tr("Нет доступных стратегий.", "No strategies available.").into());
                return;
            }
            lines.push(format!(
                "\n{}   chimera winws strategy-show <id>",
                tr("Подробнее", "Details")
            ));
        }
        "strategy-show" | "strategy-save" | "strategy-import" => {
            if let Some(id) = v["id"].as_str() {
                lines.push(format!(
                    "{} · {id} · {}",
                    text(&v["name"]),
                    text(&v["format"])
                ))
            }
            if let Some(body) = v["text"].as_str() {
                lines.push(body.trim_end().to_owned())
            }
            if let Some(warning) = v["warning"].as_str() {
                lines.push(warning.to_owned())
            }
        }
        "strategy-check" => {
            lines.push(format!(
                "{} · {}",
                text(&v["engine"]),
                if v["ok"] == true {
                    "OK"
                } else {
                    tr("Ошибка", "Failed")
                }
            ));
            lines.push(text(&v["message"]).to_owned());
        }
        "filters" | "game" | "fake" | "ipset" | "ipset-update" => {
            if let Some(mode) = v["game"].as_str() {
                lines.push(format!(
                    "{}  {mode}  ·  TCP {}  ·  UDP {}",
                    tr("Игры", "Games"),
                    text(&v["game_ranges"]["tcp"]),
                    text(&v["game_ranges"]["udp"])
                ));
            }
            if let Some(mode) = v["state"].as_str().or_else(|| v["ipset"].as_str()) {
                let count = v["count"]
                    .as_u64()
                    .or_else(|| v["ipset_count"].as_u64())
                    .unwrap_or(0);
                lines.push(format!("IP set  {mode}  ·  {count}"));
            }
            if let Some(slots) = v["slots"]
                .as_object()
                .or_else(|| v["fakes"]["slots"].as_object())
            {
                for (id, slot) in slots {
                    lines.push(format!("{id}  {}", text(&slot["current"])))
                }
            }
        }
        _ => {
            lines.push(format!("{} · {running}", text(&v["engine"])));
            let current = if v["running"] == true {
                &v["current"]
            } else {
                &v["last_strategy"]
            };
            lines.push(format!(
                "{}  {}",
                tr("Стратегия", "Strategy"),
                text(current)
            ));
            lines.push(format!("YouTube WS  {}", text(&v["youtube_ws"])));
            lines.push(format!("{}  {}", tr("Списки", "Lists"), names(&v["lists"])));
            lines.push(format!(
                "{}  {}  ·  IP  {}  ·  {}  {}",
                tr("Домены", "Domains"),
                v["list_domains"].as_u64().unwrap_or(0),
                v["list_ips"].as_u64().unwrap_or(0),
                tr("Автозапуск", "Autostart"),
                yes(ctx, &v["autostart"])
            ));
            if v["stopped"] == true {
                lines.push(
                    tr(
                        "Стратегия несовместима с новым движком. Обход остановлен.",
                        "The strategy is incompatible with the new engine. Bypass stopped.",
                    )
                    .to_owned(),
                );
            }
        }
    }
}
fn telegram(ctx: &Context, action: &str, v: &Value, lines: &mut Vec<String>) {
    let tr = |ru: &'static str, en: &'static str| if ctx.lang == "en" { en } else { ru };
    let running = running(ctx, v);
    match action {
        "stats" => {
            lines.push(format!(
                "{}  {} / {}  ·  ↑ {}  ↓ {}",
                tr("Подключения", "Connections"),
                v["active"],
                v["total"],
                text(&v["up"]),
                text(&v["down"])
            ));
            lines.push(format!(
                "WS  {}  ·  H2  {}  ·  CF  {}  ·  TCP  {}",
                v["ws"], v["h2"], v["cfproxy"], v["tcp_fallback"]
            ));
        }
        _ => {
            let host = text(&v["host"]);
            let addr = if host.contains(':') {
                format!("[{host}]")
            } else {
                host.into()
            };
            lines.push(format!("Telegram · {running} · {addr}:{}", v["port"]));
            lines.push(format!(
                "{}  {}  ·  {}  {}",
                tr("Автозапуск", "Autostart"),
                yes(ctx, &v["autostart"]),
                tr("Версия", "Version"),
                text(&v["version"])
            ));
            if ctx.show_secrets
                && let Some(link) = v["link"].as_str()
            {
                lines.push(link.to_owned());
            }
        }
    }
}
fn dns(ctx: &Context, action: &str, v: &Value, lines: &mut Vec<String>) {
    let tr = |ru: &'static str, en: &'static str| if ctx.lang == "en" { en } else { ru };
    match action {
        "state" => {
            for adapter in rows(&v["adapters"]) {
                lines.push(format!(
                    "{}  {}  ·  {}\n    DNS  {}",
                    adapter["index"],
                    text(&adapter["name"]),
                    text(&adapter["status"]),
                    names(&adapter["dns"])
                ));
            }
            if lines.is_empty() {
                lines.push(
                    tr("Сетевые адаптеры не найдены.", "No network adapters found.").to_owned(),
                );
            }
            for trial in rows(&v["trials"]) {
                lines.push(dns_trial(trial));
            }
            lines.push(format!(
                "\n{}  {}  ·  chimera providers list",
                tr("Провайдеры", "Providers"),
                rows(&v["providers"]).len()
            ));
        }
        "ping" => {
            let providers = v
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(v));
            for p in providers {
                for server in rows(&p["servers"]) {
                    let ms = server["ms"]
                        .as_u64()
                        .map(|n| format!("{n} {}", tr("мс", "ms")))
                        .unwrap_or_else(|| tr("нет ответа", "no reply").into());
                    lines.push(format!(
                        "{:<16}  {:<16}  {ms}",
                        text(&p["id"]),
                        text(&server["server"])
                    ));
                }
            }
        }
        "probe" => {
            for (key, label) in [
                ("reachable", tr("Доступен", "Reachable")),
                ("dnssec", "DNSSEC"),
                ("filter", tr("Фильтрация", "Filtering")),
                ("unblock", tr("Разблокировка", "Unblocking")),
            ] {
                lines.push(format!("{label:<16}  {}", yes(ctx, &v[key])));
            }
        }
        "record-stop" => {
            for group in rows(&v["domains"]) {
                lines.push(format!(
                    "{}  {}",
                    text(&group["domain"]),
                    names(&group["hosts"])
                ))
            }
            if lines.is_empty() {
                lines.push(tr("Новых доменов нет.", "No new domains.").into())
            }
        }
        "record-start" => lines.push(
            tr(
                "Запись началась. Для завершения выполните chimera dns record-stop.",
                "Recording started. Finish with chimera dns record-stop.",
            )
            .into(),
        ),
        "trial-confirm" | "trial-revert" => {
            let ids = if action == "trial-confirm" {
                &v["confirmed"]
            } else {
                &v["reverted"]
            };
            lines.push(format!(
                "{}  {}",
                tr("Изменено адаптеров", "Adapters changed"),
                rows(ids).len()
            ));
        }
        "probe-config" => {
            lines.push(format!(
                "{}  {}\n{}  {}",
                tr("Реклама", "Ads"),
                text(&v["ad"]),
                tr("Проверка", "Probe"),
                names(&v["bypass"])
            ));
        }
        "trial" | "set" => {
            lines.push(format!("{}  {}", text(&v["name"]), names(&v["servers"])));
            if v["trial"].is_object() {
                lines.push(dns_trial(&v["trial"]));
            }
        }
        _ => {
            if let Some(id) = v["id"].as_str() {
                lines.push(format!("{}  {id}", ctx.tr("cli.done")))
            }
        }
    }
}

fn dns_trial(t: &Value) -> String {
    let idx = &t["adapter"];
    format!(
        "{} · {} s\n  chimera dns trial-confirm {idx}\n  chimera dns trial-revert {idx}",
        text(&t["provider"]),
        t["seconds_left"]
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn private_fields_are_not_in_human_state() {
        let c = Context::new(".".into());
        let v = json!({"host":"127.0.0.1","port":1443,"secret":"HIDDEN","link":"HIDDEN","password":"HIDDEN"});
        let out = render(&c, "tg", "state", &v);
        assert!(out.contains("127.0.0.1:1443"));
        assert!(!out.contains("HIDDEN"));
    }
    #[test]
    fn failed_update_check_is_not_success() {
        let (check, _) = crate::resolve(&["update".into(), "check".into()]).unwrap();
        let (state, _) = crate::resolve(&["update".into(), "state".into()]).unwrap();
        let failure = json!({"error":"offline"});
        assert!(!crate::cli::succeeded(check, &failure));
        assert!(crate::cli::succeeded(state, &failure));
    }
    #[test]
    fn trials_include_an_actionable_revert() {
        let c = Context::new(".".into());
        let v = json!({"active":{"kind":"hosts","target":"sample","id":"1234","seconds_left":16,"phase":"pending"}});
        assert!(render(&c, "trial", "state", &v).contains("chimera trial revert 1234"));
        assert!(
            render(
                &c,
                "dns",
                "trial",
                &json!({"trial":{"adapter":7,"seconds_left":20}})
            )
            .contains("chimera dns trial-confirm 7")
        );
    }
}
