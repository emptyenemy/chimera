use super::{Context, Value};

fn names(value: &Value) -> String {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn render(ctx: &Context, args: &[String], data: &Value) -> String {
    let t = |ru: &'static str, en: &'static str| if ctx.lang == "ru" { ru } else { en };
    let yes = |v: &Value| {
        ctx.tr(if v == true {
            "cli.val.yes"
        } else {
            "cli.val.no"
        })
    };
    let name = data["name"].as_str().unwrap_or_default();
    let id = data["id"].as_str().unwrap_or_default();
    let mut lines = Vec::new();
    match args.get(1).map(String::as_str).unwrap_or_default() {
        "ping" => {
            let result = if data["ok"] == true {
                if let Some(ms) = data["ms"].as_u64() {
                    format!(
                        "{} · {ms} {}",
                        data["ip"].as_str().unwrap_or_default(),
                        t("мс", "ms")
                    )
                } else {
                    t("Файл доступен", "File available").into()
                }
            } else {
                data["reason"]
                    .as_str()
                    .unwrap_or(t("Нет ответа", "No response"))
                    .into()
            };
            lines.push(format!("{name}  {result}"));
        }
        "background" => {
            for (field, title) in [
                ("refresh", t("Обновление IP", "IP refresh")),
                ("check", t("Проверка", "Health check")),
            ] {
                lines.push(format!(
                    "{title}  {} · {} {}",
                    yes(&data[format!("{field}_enabled")]),
                    data[format!("{field}_interval")],
                    t("с", "s")
                ));
            }
            lines.push(format!(
                "{}  {}",
                t("Автопереключение", "Automatic failover"),
                yes(&data["autoswitch_enabled"])
            ));
            let priority = names(&data["provider_order"]);
            if !priority.is_empty() {
                lines.push(format!("{}  {priority}", t("Порядок", "Priority")));
            }
        }
        "provider-add" => lines.push(format!("{name}  [{id}]")),
        "source-add" | "source-auto" | "source-update" | "source-check" => {
            lines.push(format!("{name}  [{id}]"));
            let check = &data["source"]["check"];
            if let Some(n) = check["count"].as_u64() {
                let freshness = if check["fresh"] == true {
                    t("Актуально", "Up to date")
                } else {
                    t("Есть изменения", "Changes available")
                };
                lines.push(format!(
                    "{freshness} · {n} (+{} / −{})",
                    check["added"], check["removed"]
                ));
            }
            lines.push(format!(
                "{}  {}",
                t("Автообновление", "Auto-update"),
                yes(&data["auto"])
            ));
            if data["applied"] == true {
                lines.push(ctx.tr("cli.status.hosts_on"));
            }
        }
        _ => {
            let state = data.get("state").unwrap_or(data);
            let applied = ctx.tr(if state["applied"] == true {
                "cli.status.hosts_on"
            } else {
                "cli.status.hosts_off"
            });
            let count = ctx.trn(
                "cli.status.hosts_count",
                state["count"].as_u64().unwrap_or(0) as usize,
            );
            lines.push(format!("{applied}{count}"));
            lines.push(format!(
                "{}  {}",
                t("Включено", "Enabled"),
                yes(&state["enabled"])
            ));
            if let Some(health) = state.get("health").filter(|h| h.is_object()) {
                lines.push(format!(
                    "{}  {}/{}",
                    t("Доступно", "Reachable"),
                    health["alive"],
                    health["total"]
                ));
            }
            for (id, bound) in state["assignments"].as_object().into_iter().flatten() {
                let binding = if bound == true {
                    t("Файл hosts", "Hosts file").into()
                } else {
                    names(bound)
                };
                lines.push(format!("  {id} → {binding}"));
            }
            if let Some(providers) = data["providers"].as_array() {
                lines.push(t("Провайдеры", "Providers").into());
                for p in providers {
                    lines.push(format!(
                        "  {}  [{}]  {}",
                        p["name"].as_str().unwrap_or_default(),
                        p["id"].as_str().unwrap_or_default(),
                        p["type"].as_str().unwrap_or_default()
                    ));
                }
                lines.push(t("Списки", "Lists").into());
                for list in data["lists"].as_array().into_iter().flatten() {
                    lines.push(format!(
                        "  {}  ({})",
                        list["name"].as_str().unwrap_or_default(),
                        list["count"]
                    ));
                }
            }
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn localized_state_and_provider_names() {
        let mut ctx = Context::new(".".into());
        let state = json!({"applied":true,"enabled":true,"count":2,"assignments":{"custom":true,"dns":["example"]}});
        let args = ["hosts".into(), "state".into()];
        let ru = render(&ctx, &args, &state);
        assert!(ru.contains("записей 2") && ru.contains("dns → example"));
        ctx.lang = "en".into();
        let en = render(&ctx, &args, &state);
        assert!(en.contains("2 entries") && en.contains("custom → Hosts file"));
    }
}
