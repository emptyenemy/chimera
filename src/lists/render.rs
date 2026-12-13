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
        "find" => {
            return items(data)
                .iter()
                .map(|s| {
                    format!(
                        "{} · {}\n{}",
                        s["name"].as_str().unwrap_or_default(),
                        if s["local"] == true {
                            "Chimera"
                        } else {
                            "v2fly"
                        },
                        items(&s["domains"])
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n")
                    )
                })
                .collect::<Vec<_>>()
                .join("\n\n");
        }
        "import-service" => return format!("{} · {}", arg(2), data["count"]),
        "show" if data.is_array() => {
            for row in items(data) {
                out.push(format!(
                    "{}: {}",
                    row["name"].as_str().unwrap_or_default(),
                    row["count"]
                ));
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
