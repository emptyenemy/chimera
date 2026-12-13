use crate::Context;
use serde_json::Value;

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn rows(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn joined(v: &Value) -> String {
    rows(v).iter().map(text).collect::<Vec<_>>().join(", ")
}

fn sections(ctx: &Context, d: &Value, lines: &mut Vec<String>) {
    if d["left_id"].is_string() && d["ok"] == true {
        lines.push(format!(
            "{} → {}",
            text(&d["left_id"]),
            text(&d["right_id"])
        ));
    }
    for section in rows(&d["sections"]) {
        let mut title = text(&section["title"]).to_owned();
        if section["provider_dependent"] == true {
            title.push_str(&ctx.tr("cli.config.provider_dependent"));
        }
        lines.push(title);
        lines.extend(
            rows(&section["changes"])
                .iter()
                .map(|s| format!("  {}", text(s))),
        );
        lines.extend(
            rows(&section["confirm"])
                .iter()
                .map(|s| format!("  ! {}", text(s))),
        );
        lines.extend(
            rows(&section["skipped"])
                .iter()
                .map(|s| ctx.tr("cli.config.skipped_item").replace("{item}", text(s))),
        );
    }
    for key in ["warnings", "invalid"] {
        lines.extend(rows(&d[key]).iter().map(|s| format!("! {}", text(s))));
    }
    for (flag, key) in [
        ("identical", "msg.backup.compare.identical"),
        ("needs_confirm", "cli.config.needs_confirm"),
        ("requires_admin", "msg.backup.admin_required"),
    ] {
        if d[flag] == true {
            lines.push(ctx.tr(key));
        }
    }
}

/// Human-readable rendering is separate from the versioned JSON protocol.
pub fn render(ctx: &Context, args: &[String], d: &Value) -> String {
    let mut lines = vec![];
    match args.get(1).map(String::as_str).unwrap_or_default() {
        "show" => {
            return ctx
                .tr("cli.lang.show")
                .replace("{lang}", text(&d["lang"]))
                .replace("{system}", text(&d["system"]))
                .replace("{setting}", text(&d["setting"]));
        }
        "set" if args[0] == "lang" => {
            return ctx
                .tr("cli.lang.set")
                .replace("{setting}", text(&d["lang"]));
        }
        "catalog" => {
            return ctx
                .trn(
                    "cli.lang.catalog",
                    d["catalog"].as_object().map_or(0, |m| m.len()),
                )
                .replace("{lang}", text(&d["lang"]));
        }
        "get" if args.len() == 3 => {
            return d["value"]
                .as_str()
                .map_or_else(|| d["value"].to_string(), str::to_owned);
        }
        "export" if d["file"].is_string() => {
            return ctx
                .tr("cli.config.written")
                .replace("{path}", text(&d["file"]));
        }
        "export" => return text(&d["config"]).to_owned(),
        "import-preview" | "restore-preview" | "compare" => sections(ctx, d, &mut lines),
        "import" => {
            for field in ["applied", "skipped"] {
                for (id, items) in d[field].as_object().into_iter().flatten() {
                    for item in rows(items) {
                        lines.push(if field == "applied" {
                            format!("{id}  {}", text(item))
                        } else {
                            ctx.tr("cli.config.skipped_in")
                                .replace("{section}", id)
                                .replace("{item}", text(item))
                        });
                    }
                }
            }
            if let Some(path) = d["backup"].as_str() {
                lines.push(ctx.tr("cli.config.backup").replace("{path}", path));
            }
        }
        "backup" => return ctx.tr("cli.backup.created").replace("{id}", text(&d["id"])),
        "backups" => {
            if rows(d).is_empty() {
                return ctx.tr("cli.backup.empty");
            }
            for entry in rows(d) {
                let detail = if entry["valid"] == true {
                    joined(&entry["sections"])
                } else {
                    format!("! {}", text(&entry["error"]))
                };
                lines.push(format!(
                    "{}  {}  {detail}",
                    text(&entry["id"]),
                    entry["created_at"].as_str().unwrap_or("—")
                ));
            }
            return lines.join("\n");
        }
        "restore" => {
            if !rows(&d["restored"]).is_empty() {
                lines.push(
                    ctx.tr("cli.backup.restored")
                        .replace("{sections}", &joined(&d["restored"])),
                );
            }
            if d["rolled_back"] == true {
                lines.push(ctx.tr("cli.backup.rolled_back"));
            }
            if let Some(id) = d["backup"].as_str() {
                lines.push(ctx.tr("cli.backup.inverse").replace("{id}", id));
            }
        }
        "verify" => {
            for check in rows(&d["checks"]) {
                lines.push(format!(
                    "{}  {}",
                    text(&check["domain"]),
                    text(&check["status"])
                ));
            }
            if d["saved"] == true {
                lines.push(
                    ctx.tr("cli.verified.saved")
                        .replace("{id}", text(&d["backup"]["id"])),
                );
            }
        }
        "verified" => {
            let b = &d["backup"];
            if b.is_object() {
                lines.push(format!("{}  {}", text(&b["id"]), text(&b["checked_at"])));
                lines.push(
                    rows(&b["checks"])
                        .iter()
                        .map(|c| text(&c["domain"]))
                        .collect::<Vec<_>>()
                        .join(", "),
                );
            } else if d["error"].is_null() {
                return ctx.tr("cli.verified.empty");
            }
        }
        _ => return serde_json::to_string_pretty(d).unwrap_or_default(),
    }
    if rows(&d["errors"]).is_empty()
        && let Some(message) = d["error"].as_str()
    {
        lines.push(message.to_owned());
    }
    for key in ["errors", "rollback_errors"] {
        lines.extend(
            rows(&d[key])
                .iter()
                .map(|s| ctx.tr("cli.config.error_item").replace("{error}", text(s))),
        );
    }
    if lines.is_empty() {
        ctx.tr("cli.config.nothing")
    } else {
        lines.join("\n")
    }
}
