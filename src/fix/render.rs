use super::{Context, STEPS, Value, rows};

fn label<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("—")
}

fn line(ctx: &Context, row: &Value, diagnosis: bool) -> String {
    let result = if diagnosis { row } else { &row["after"] };
    let text = if !row["skipped"].is_null() {
        ctx.tr("cli.fix.row.skipped")
    } else if result["ok"] == true {
        if let Some(kind) = row["fix"]["kind"].as_str() {
            let via = ctx
                .tr(&format!("cli.fix.via.{kind}"))
                .replace("{id}", label(&row["fix"], "id"));
            ctx.tr("cli.fix.row.fixed").replace("{via}", &via)
        } else {
            ctx.tr("cli.fix.row.ok")
        }
    } else {
        let reasons = rows(&result["reasons"])
            .iter()
            .filter_map(Value::as_str)
            .map(|r| ctx.tr(&format!("cli.fix.reason.{r}")))
            .collect::<Vec<_>>()
            .join(", ");
        let text = if diagnosis {
            ctx.tr("cli.fix.row.check")
                .replace(
                    "{covered}",
                    &result["covered"].as_u64().unwrap_or_default().to_string(),
                )
                .replace(
                    "{total}",
                    &result["total"].as_u64().unwrap_or_default().to_string(),
                )
        } else {
            let hint = row["hint"].as_str().unwrap_or("nothing_helped");
            ctx.tr("cli.fix.row.broken")
                .replace("{hint}", &ctx.tr(&format!("cli.fix.hint.{hint}")))
        };
        let reason = if reasons.is_empty() {
            ctx.tr("cli.fix.reason.error")
        } else {
            reasons
        };
        text.replace("{reason}", &reason)
    };
    text.replace("{name}", label(row, "name"))
}

pub fn render(ctx: &Context, action: &str, data: &Value) -> String {
    match action {
        "report" => {
            let tail = match data["url"].as_str() {
                Some(url) => ctx.tr("cli.fix.report_url").replace("{url}", url),
                None => ctx
                    .tr("cli.fix.report_copy")
                    .replace("{url}", label(data, "form")),
            };
            return format!("{}\n\n{tail}", label(data, "text"));
        }
        "services" => {
            return rows(data)
                .iter()
                .map(|row| {
                    let targets = rows(&row["targets"])
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>();
                    format!("{}  {}", label(row, "name"), targets.join(", "))
                })
                .collect::<Vec<_>>()
                .join("\n");
        }
        "methods" => {
            return STEPS
                .iter()
                .map(|&step| {
                    let enabled = rows(&data["enabled"]).iter().any(|s| s == step);
                    let options = rows(&data["candidates"][step])
                        .iter()
                        .map(|p| {
                            let id = label(p, "id");
                            if rows(&data["exclude"][step]).iter().any(|v| v == id) {
                                format!("−{id}")
                            } else {
                                id.to_owned()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("[{}] {step}  {options}", if enabled { "x" } else { " " })
                        .trim_end()
                        .to_owned()
                })
                .collect::<Vec<_>>()
                .join("\n");
        }
        _ => (),
    }
    let diagnosis = action == "check";
    let session = if data["active"].is_null() {
        &data["last"]
    } else {
        &data["active"]
    };
    let mut lines = vec![];
    if !diagnosis {
        let Some(phase) = session["phase"].as_str() else {
            return ctx.tr("cli.fix.none");
        };
        if session["reason"] == "panic" {
            lines.push(
                if ctx.lang == "ru" {
                    "Подбор прерван командой panic."
                } else {
                    "Tuning stopped by panic."
                }
                .into(),
            );
        } else {
            lines.push(ctx.tr(&format!("cli.fix.phase.{phase}")));
        }
        let current = &session["current"];
        if let Some(step) = current["step"].as_str() {
            lines.push(
                ctx.tr("cli.fix.progress")
                    .replace("{step}", &ctx.tr(&format!("cli.fix.step.{step}")))
                    .replace("{candidate}", label(current, "candidate"))
                    .replace(
                        "{n}",
                        &current["index"]
                            .as_u64()
                            .unwrap_or_default()
                            .saturating_add(1)
                            .to_string(),
                    )
                    .replace(
                        "{total}",
                        &current["total"].as_u64().unwrap_or_default().to_string(),
                    ),
            );
        }
    }
    let report = if diagnosis { data } else { &session["report"] };
    if report["offline"] == true {
        lines.push(ctx.tr("cli.fix.offline"))
    }
    if report["benchmark"] == true {
        for row in rows(&session["log"]) {
            let status = row["error"]
                .as_str()
                .or(row["rejected"].as_str())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!(
                        "{}/{}  {} ms",
                        row["covered"], report["services"][0]["before"]["total"], row["ms"]
                    )
                });
            lines.push(format!("{}  {status}", label(row, "candidate")));
        }
        if let Some(reason) = report["steps"][0]["skipped"].as_str() {
            lines.push(reason.to_string());
        }
        return lines.join("\n");
    }
    for row in rows(&report["services"]) {
        lines.push(line(ctx, row, diagnosis))
    }
    if session["phase"] == "done"
        && rows(&report["steps"])
            .iter()
            .any(|s| !s["chosen"].is_null())
    {
        lines.push(ctx.tr("cli.fix.revert_hint"));
    }
    lines.join("\n")
}
