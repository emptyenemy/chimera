//! Localized text output, using the same structured result as the editor.
use crate::Context;
use serde_json::Value;

fn items(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn report(ctx: &Context, row: &Value, out: &mut Vec<String>) {
    let count = |key: &str| {
        let n = row[key]
            .as_u64()
            .map_or_else(|| items(&row[key]).len(), |n| n as usize);
        ctx.trn(&format!("cli.lists.n_{key}"), n)
    };
    let errors = if row["ok"] == true {
        ctx.tr("cli.lists.no_errors")
    } else {
        count("errors")
    };
    let warnings = if items(&row["warnings"]).is_empty() {
        String::new()
    } else {
        format!(", {}", count("warnings"))
    };
    out.push(
        ctx.tr("cli.lists.check_line")
            .replace("{errors}", &errors)
            .replace("{warnings}", &warnings)
            .replace("{entries}", &count("entries"))
            .replace("{domains}", &count("domains"))
            .replace("{networks}", &count("networks"))
            .replace("{name}", row["name"].as_str().unwrap_or_default()),
    );
    for (field, key) in [
        ("errors", "cli.lists.kind_error"),
        ("warnings", "cli.lists.kind_warning"),
    ] {
        for issue in items(&row[field]) {
            let at = if let Some(line) = issue["line"].as_u64() {
                ctx.tr("cli.lists.at_line")
                    .replace("{line}", &line.to_string())
            } else {
                ctx.tr("cli.lists.at_file")
            };
            let mut line = ctx
                .tr("cli.lists.problem")
                .replace("{kind}", &ctx.tr(key))
                .replace("{where}", &at)
                .replace("{problem}", issue["problem"].as_str().unwrap_or_default());
            if let Some(entry) = issue["entry"].as_str().filter(|s| !s.is_empty()) {
                line.push_str(&format!(" ({entry})"));
            }
            out.push(crate::diagnostics::mask(&line));
        }
    }
}

fn find_summary(ctx: &Context, query: &str, data: &Value) -> String {
    let en = ctx.lang == "en";
    let rows = items(data);
    let Some(first) = rows.first() else {
        return if en {
            "No matching services. Try a name or domain.\n  chimera lists find discord.com"
        } else {
            "Совпадений нет. Введите название сервиса или домен.\n  chimera lists find discord.com"
        }
        .into();
    };
    let mut out = Vec::new();
    for row in rows {
        let name = row["name"].as_str().unwrap_or_default();
        let source = if row["local"] == true {
            if en { "local" } else { "мой список" }
        } else {
            "v2fly"
        };
        let domains = items(&row["domains"]);
        let networks = items(&row["networks"]);
        let mut line = format!(
            "{name}  ·  {source}  ·  {}",
            ctx.trn("cli.lists.n_domains", domains.len())
        );
        if !networks.is_empty() {
            line.push_str(&format!(
                "  ·  {}",
                ctx.trn("cli.lists.n_networks", networks.len())
            ));
        }
        out.push(line);
        if out.len() == 1 {
            let samples = examples(query, name, domains, networks);
            if !samples.is_empty() {
                out.push(format!("  {samples}"));
            }
        }
    }
    let name = first["name"].as_str().unwrap_or_default();
    if super::valid_name(name) && !name.starts_with('-') {
        let action = if first["local"] == true {
            "show"
        } else {
            "import-service"
        };
        out.push(format!("\n  chimera lists {action} {name}"));
    }
    out.push(
        if en {
            "Full results with --json"
        } else {
            "Все адреса — с флагом --json"
        }
        .into(),
    );
    out.join("\n")
}

// Keep SSH output short even for catalogs with thousands of entries.
// Prefer recognizable example domains without changing the order in JSON.
fn examples(query: &str, name: &str, domains: &[Value], networks: &[Value]) -> String {
    let brand = name.to_ascii_lowercase();
    let host = super::services::host_query(query);
    let mut candidates = domains
        .iter()
        .chain(networks)
        .filter_map(Value::as_str)
        .filter(|s| {
            s.len() <= 52
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-:/_".contains(&c))
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|s| {
        if host.as_ref().is_some_and(|h| {
            h.strip_suffix(*s)
                .is_some_and(|p| p.is_empty() || p.ends_with('.'))
        }) {
            return 0;
        }
        if let Some((label, "com" | "net" | "org")) = s.split_once('.') {
            if label == brand {
                return 1;
            }
            if label.starts_with(&brand) && !label.contains('-') {
                return 2;
            }
        }
        if s.starts_with(&brand) { 3 } else { 4 }
    });
    let mut samples = Vec::new();
    let mut used = 0;
    for entry in candidates {
        if used + entry.len() <= 52 {
            used += entry.len() + 2;
            samples.push(entry);
            if samples.len() == 3 {
                break;
            }
        }
    }
    let mut line = samples.join(", ");
    if !line.is_empty() && samples.len() < domains.len() + networks.len() {
        line.push_str(" …");
    }
    line
}

pub fn render(ctx: &Context, args: &[String], data: &Value) -> String {
    let tr = |key: &str| ctx.tr(&format!("cli.lists.{key}"));
    let arg = |i: usize| args.get(i).map_or("", String::as_str);
    let joined = |key: &str, sep: &str, fallback: &str| {
        let names = items(&data[key])
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        if names.is_empty() {
            tr(fallback)
        } else {
            names.join(sep)
        }
    };
    let mut out = vec![];
    match arg(1) {
        "find" => return find_summary(ctx, arg(2), data),
        "import-service" => {
            let created = tr("created").replace("{name}", arg(2));
            let count = ctx.trn(
                "cli.lists.n_domains",
                data["count"].as_u64().unwrap_or(0) as usize,
            );
            out.push(format!("{created}  {count}"));
            out.push(format!("  chimera lists show {}", arg(2)));
        }
        "show" if data.is_array() => {
            let rows = items(data);
            let width = rows
                .iter()
                .filter_map(|row| row["name"].as_str())
                .map(str::len)
                .max()
                .unwrap_or_default()
                .clamp(6, 28);
            if !rows.is_empty() {
                let (title, total) = if ctx.lang == "en" {
                    ("List", "Entries")
                } else {
                    ("Список", "Записей")
                };
                out.push(format!("  {title:<width$}  {total:>7}"));
            }
            for row in rows {
                let name = row["name"].as_str().unwrap_or_default();
                let count = row["count"].as_u64().unwrap_or(0);
                let mut line = format!("  {name:<width$}  {count:>7}");
                for (key, label) in [("winws", "zapret"), ("proxy", "proxy"), ("hosts", "hosts")] {
                    if row[key] == true {
                        line.push_str("  ");
                        line.push_str(label);
                    }
                }
                out.push(line);
            }
        }
        "show" => out.push(joined("domains", "\n", "empty")),
        "validate" => {
            for row in items(&data["lists"]) {
                report(ctx, row, &mut out);
            }
        }
        "add" | "remove" => {
            let count = |key: &str| items(&data[key]).len().to_string();
            let key = if arg(1) == "add" { "added" } else { "removed" };
            let mut line = tr(key).replace("{count}", &count(key));
            if !items(&data["skipped"]).is_empty() {
                line.push_str(&tr("added_skipped").replace("{count}", &count("skipped")));
            }
            out.push(line);
        }
        "rename" => out.push(
            tr("renamed")
                .replace("{old}", arg(2))
                .replace("{new}", arg(3)),
        ),
        "save" | "create" | "delete" => {
            out.push(tr(&format!("{}d", arg(1))).replace("{name}", arg(2)))
        }
        "apply" => {
            out.push(tr("applied").replace("{names}", &joined("applied", ", ", "applied_none")));
            out.push(tr("used_by").replace("{modules}", &joined("modules", ", ", "used_by_none")));
        }
        _ => (),
    }
    for error in items(&data["apply_errors"]) {
        let msg = error["error"].as_str().unwrap_or_default();
        out.push(
            tr("apply_error")
                .replace("{module}", error["module"].as_str().unwrap_or_default())
                .replace("{error}", &crate::diagnostics::mask(&ctx.tr(msg))),
        );
    }
    if out.is_empty() {
        tr("none")
    } else {
        out.join("\n")
    }
}
