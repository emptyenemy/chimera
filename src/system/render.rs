use crate::Context;
use serde_json::Value;

pub fn render(ctx: &Context, args: &[String], data: &Value) -> String {
    let lang = |ru: &'static str, en: &'static str| if ctx.lang == "ru" { ru } else { en };
    let yes = |field: &str| {
        ctx.tr(if data[field] == true {
            "cli.val.yes"
        } else {
            "cli.val.no"
        })
    };
    let action = args.get(1).map(String::as_str).unwrap_or_default();
    match args.first().map(String::as_str) {
        Some("autostart") => format!("{}  {}", lang("Автозапуск", "Autostart"), yes("enabled")),
        Some("discord") => {
            if let Some(note) = data["note"].as_str() {
                return note.to_owned();
            }
            let mut lines = Vec::new();
            for entry in data["cleared"].as_array().into_iter().flatten() {
                let name = entry["name"].as_str().unwrap_or("Discord");
                let dirs = entry["cleared_dirs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>();
                let details = if dirs.is_empty() {
                    lang("кэш уже пуст", "cache already empty").to_owned()
                } else {
                    dirs.join(", ")
                };
                lines.push(format!("{name}  {details}"));
            }
            lines.push(format!(
                "{}  {} {}",
                lang("Освобождено", "Freed"),
                data["freed_bytes"],
                lang("байт", "bytes")
            ));
            lines.join("\n")
        }
        Some("path") => {
            let dir = data["dir"].as_str().unwrap_or_default();
            if let Some(launcher) = data["launcher"].as_str() {
                let message = match (action, data["changed"] == true) {
                    ("add", true) => lang("Ссылка создана", "Launcher created"),
                    ("add", false) => lang("Команда уже установлена", "Launcher already installed"),
                    ("remove", true) => lang("Ссылка удалена", "Launcher removed"),
                    ("remove", false) => {
                        lang("Ссылки на эту копию нет", "No launcher for this copy")
                    }
                    _ if data["in_path"] == true => {
                        lang("Команда установлена", "Launcher installed")
                    }
                    _ => lang("Команда не установлена", "Launcher missing"),
                };
                let mut out = format!("{message}  {launcher}");
                if action == "show" {
                    out.push_str(&format!(
                        "\n{}",
                        ctx.tr("cli.path.dir").replace("{dir}", dir)
                    ));
                }
                if action != "remove" && data["bin_on_path"] == false {
                    out.push_str(lang(
                        "\nДобавьте ~/.local/bin в PATH, чтобы вызывать chimera из терминала.",
                        "\nAdd ~/.local/bin to PATH to run chimera from a terminal.",
                    ));
                }
                return out;
            }
            match (action, data["changed"] == true) {
                ("add", true) => ctx.tr("cli.path.added").replace("{dir}", dir),
                ("add", false) => ctx.tr("cli.path.already"),
                ("remove", true) => ctx.tr("cli.path.removed").replace("{dir}", dir),
                ("remove", false) => ctx.tr("cli.path.not_there"),
                _ => format!(
                    "{}\n{}",
                    ctx.tr("cli.path.dir").replace("{dir}", dir),
                    ctx.tr("cli.path.in_path")
                        .replace("{value}", &yes("in_path"))
                ),
            }
        }
        Some("service") => {
            if let Some(text) = data["preview"].as_str() {
                return text.to_owned();
            }
            match action {
                "status" => {
                    let pid = data["pid"]
                        .as_u64()
                        .map(|pid| format!(" (PID {pid})"))
                        .unwrap_or_default();
                    let state = if let Some(error) = data["error"].as_str() {
                        format!(
                            "{}  {error}",
                            lang("Статус недоступен", "Status unavailable")
                        )
                    } else {
                        ctx.tr("msg.modules.service.service_running")
                            .replace("{p0}", &yes("running"))
                            .replace("{p1}", &pid)
                    };
                    format!(
                        "{}  {}\n{state}",
                        lang("Служба установлена", "Service installed"),
                        yes("installed")
                    )
                }
                "start" => ctx.tr("msg.modules.service.service_started"),
                "stop" if data["signaled"] == false => {
                    ctx.tr("msg.modules.service.service_is_not_running")
                }
                "stop" => ctx.tr("msg.modules.service.stop_signal_sent"),
                "install" => lang("Служба установлена.", "Service installed.").to_owned(),
                "uninstall" => lang("Служба удалена.", "Service uninstalled.").to_owned(),
                _ => String::new(),
            }
        }
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn preview_is_verbatim_and_status_localizes() {
        let mut ctx = Context::new(".".into());
        let args = ["service".into(), "status".into()];
        let data = json!({"pid":42,"installed":true,"running":true});
        assert!(render(&ctx, &args, &data).contains("да (PID 42)"));
        ctx.lang = "en".into();
        assert!(render(&ctx, &args, &data).contains("yes (PID 42)"));
        assert_eq!(
            render(
                &ctx,
                &["service".into(), "install".into()],
                &json!({"preview":"abc\n"})
            ),
            "abc\n"
        );
    }
}
