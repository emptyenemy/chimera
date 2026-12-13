//! Localized CLI help and machine-readable documentation from the same
//! command definitions used by the argument parser. Never opens runtime files.
use crate::{Action, Arg, Context, PROTOCOL, VERSION, catalog};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::sync::LazyLock;

const TOPICS: [&str; 3] = ["commands", "layout", "output"];
const LEVELS: [&str; 3] = ["read", "app", "system"];
const CODES: [&str; 4] = ["0", "1", "2", "3"];
const FIELDS: [&str; 6] = ["schema", "ok", "command", "level", "data", "error"];
const MIN_SKILL: &str = "1.0.0";
const MAX_SKILL: &str = "1.99.99";
static LAYOUT: LazyLock<Vec<[String; 3]>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("layout.json")).expect("embedded layout schema")
});

// The shared translations describe the legacy desktop in a few places.
fn text(ctx: &Context, key: &str) -> String {
    let (ru, en) = match key {
        "cli.group.start" => (
            "запустить Chimera в фоне",
            "start Chimera in the background",
        ),
        "cli.cmd.start.summary" => (
            "Запустить Chimera в фоне без окна.",
            "Start Chimera in the background without opening a window.",
        ),
        "cli.cmd.stop.ui" => ("Выход из программы", "Quit Chimera"),
        "cli.group.service" => ("фоновая служба", "background service"),
        "cli.cmd.service.summary" => (
            "Управление фоновой службой. Доступны install, uninstall, start, stop, status и run. Для проверки установки или удаления используйте --dry-run.",
            "Manage the background service with install, uninstall, start, stop, status or run. Preview installation or removal with --dry-run.",
        ),
        "cli.group.autostart" => ("автозапуск Chimera", "start Chimera at sign-in"),
        "cli.cmd.autostart.state.summary" => (
            "Включён ли автозапуск Chimera.",
            "Check whether Chimera starts at sign-in.",
        ),
        "cli.cmd.autostart.set.summary" => (
            "Включить или выключить автозапуск Chimera.",
            "Enable or disable starting Chimera at sign-in.",
        ),
        "cli.cmd.autostart.set.ui" | "cli.cmd.autostart.state.ui" => {
            ("Настройки → Автозапуск", "Settings → Autostart")
        }
        "cli.cmd.tui.summary" => (
            "Терминальный интерфейс. Стрелки выбирают пункт, Enter выполняет действие, Esc возвращает в меню. Для простого меню с номерами укажите --simple.",
            "Open the terminal interface. Use the arrow keys to select an item, Enter to run it and Esc to return to the menu. Use --simple for a numbered menu.",
        ),
        "cli.cmd.lang.set.summary" => (
            "Выбрать язык программы. auto берёт язык системы, ru и en задают язык явно. Флаг --lang меняет язык на один запуск.",
            "Set the language to auto for the system language, ru for Russian or en for English. The --lang flag overrides this setting for one invocation.",
        ),
        "cli.cmd.config.set.summary" => (
            "Изменить настройку. Доступные ключи и текущие значения показывает chimera config get.",
            "Change an application setting. Use chimera config get to inspect keys and current values.",
        ),
        "docs.flag.root" => (
            "папка программы с config.json и lists/",
            "application folder containing config.json and lists/",
        ),
        "docs.flag.headless" => ("запустить без окна", "run without a window"),
        "docs.flag.window" => ("открыть окно Chimera", "open the Chimera window"),
        "docs.secrets" => (
            "В состоянии прокси ссылки и ключи скрыты. Используйте --show-secrets только по просьбе пользователя. Команда tg link показывает ссылку для подключения Telegram.",
            "Proxy status hides links and keys. Use --show-secrets only at the user's request. The tg link command displays the Telegram connection link.",
        ),
        "docs.json.error" => (
            "При ошибке запуска команды содержит code (usage, not_running или error), message и, если доступны, key и params. При неуспешной проверке подробности остаются в data.",
            "Command errors include code (usage, not_running or error), message and, when available, key and params. Failed checks keep their details in data.",
        ),
        "docs.json.level" => (
            "read | app | system — уровень выполненной команды",
            "read | app | system — level of the executed command",
        ),
        "docs.layout.config_json" => (
            "Настройки программы. Используйте chimera config get и chimera config set.",
            "Application settings. Use chimera config get and chimera config set.",
        ),
        _ => return ctx.tr(key),
    };
    (if ctx.lang == "en" { en } else { ru }).to_owned()
}

fn label(ctx: &Context, arg: &Arg) -> String {
    if arg.name.is_ascii() {
        arg.name.clone()
    } else {
        ctx.tr(&format!("cli.argname.{}", arg.slug))
    }
}
fn arg_help(ctx: &Context, action: &Action, arg: &Arg) -> String {
    let key = format!("cli.cmd.{}.arg.{}", action.key(), arg.slug);
    let note = ctx.tr(&key);
    if note == key { String::new() } else { note }
}
fn optional(arg: &Arg) -> bool {
    arg.optional || matches!(arg.kind.as_str(), "names" | "rest")
}
fn metavar(ctx: &Context, arg: &Arg) -> String {
    match arg.kind.as_str() {
        "switch" => format!("[--{}]", arg.name),
        _ if arg.flag => format!("[--{} <{}>]", arg.name, arg.name),
        kind => {
            let name = match kind {
                "names" | "names1" | "rest" => format!("{}…", label(ctx, arg)),
                "bool" => "on|off".to_owned(),
                "choice" if !arg.choices.is_empty() => arg.choices.join("|"),
                _ => label(ctx, arg),
            };
            if optional(arg) {
                format!("[{name}]")
            } else {
                format!("<{name}>")
            }
        }
    }
}

pub fn usage(ctx: &Context, action: &Action) -> String {
    let mut line = format!("chimera {}", action.command());
    for arg in &action.args {
        line.push(' ');
        line.push_str(&metavar(ctx, arg));
    }
    line
}

fn summary(ctx: &Context, action: &Action) -> String {
    text(ctx, &format!("cli.cmd.{}.summary", action.key()))
}
fn ui(ctx: &Context, action: &Action) -> String {
    text(ctx, &format!("cli.cmd.{}.ui", action.key()))
}
fn group_title(ctx: &Context, group: &str) -> String {
    text(ctx, &format!("cli.group.{group}"))
}
fn level(ctx: &Context, name: &str) -> String {
    ctx.tr(&format!("cli.level.{name}"))
}

fn groups() -> Vec<&'static str> {
    let mut groups = Vec::new();
    for a in catalog() {
        if !groups.contains(&a.group.as_str()) {
            groups.push(a.group.as_str());
        }
    }
    groups
}

fn action_help(ctx: &Context, action: &Action) -> String {
    let mut lines = vec![
        usage(ctx, action),
        String::new(),
        summary(ctx, action),
        String::new(),
    ];
    if !action.args.is_empty() {
        lines.push(ctx.tr("cli.help.params"));
        for arg in &action.args {
            let name = if arg.flag {
                format!("--{}", arg.name)
            } else {
                label(ctx, arg)
            };
            let mut note = arg_help(ctx, action, arg);
            if arg.kind == "choice" && !arg.choices.is_empty() && !arg.flag {
                note.push_str(&format!(" ({})", arg.choices.join(", ")));
            }
            lines.push(format!("  {name:<14} {note}").trim_end().to_owned());
        }
        lines.push(String::new());
    }
    lines.push(
        ctx.tr("cli.help.level")
            .replace("{level}", &level(ctx, &action.level)),
    );
    lines.push(ctx.tr("cli.help.ui").replace("{ui}", &ui(ctx, action)));
    if !action.examples.is_empty() {
        lines.push(String::new());
        lines.push(ctx.tr("cli.help.examples"));
        lines.extend(action.examples.iter().map(|e| format!("  {e}")));
    }
    lines.join("\n")
}

fn codes(ctx: &Context) -> String {
    CODES
        .map(|c| format!("  {c}  {}", ctx.tr(&format!("cli.exit.{c}"))))
        .join("\n")
}

fn main_help(ctx: &Context) -> String {
    let mut rows = Vec::new();
    for group in groups() {
        let actions = catalog()
            .iter()
            .filter(|a| a.group == group && !a.name.is_empty())
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join("|");
        let title = group_title(ctx, group);
        let names = format!("{group} {actions}");
        if names.chars().count() > 46 {
            rows.push(format!("  {group:<46} {title}"));
            // Wrap on action boundaries, including long groups on small terminals.
            let mut line = String::from("      ");
            for name in actions.split('|') {
                if line.len() + name.len() + 2 > 78 {
                    rows.push(line);
                    line = String::from("      ");
                }
                if line.len() > 6 {
                    line.push_str(", ");
                }
                line.push_str(name);
            }
            rows.push(line);
        } else {
            rows.push(format!("  {:<46} {title}", names.trim_end()));
        }
    }
    let template = ctx.tr("cli.help.main");
    let mut lines = Vec::new();
    for line in template.lines() {
        if line.contains("--browser") {
            if cfg!(feature = "desktop") {
                lines.push(format!(
                    "  chimera --window         {}",
                    text(ctx, "docs.flag.window")
                ));
            }
            lines.push(format!(
                "  chimera --headless       {}",
                text(ctx, "docs.flag.headless")
            ));
        } else {
            if line.trim_start().starts_with("--json ") {
                let path = if ctx.lang == "en" { "dir" } else { "путь" };
                lines.push(format!(
                    "  {:<16} {}",
                    format!("--root <{path}>"),
                    text(ctx, "docs.flag.root")
                ));
            }
            lines.push(match line {
                "{commands}" => rows.join("\n"),
                "{codes}" => codes(ctx),
                _ => line.to_owned(),
            });
        }
    }
    lines.join("\n")
}

pub fn help(ctx: &Context, args: &[String]) -> String {
    let mut words = args
        .iter()
        .map(String::as_str)
        .filter(|s| !matches!(*s, "help" | "-h" | "--help"));
    let Some(group) = words.next() else {
        return main_help(ctx);
    };
    let actions: Vec<_> = catalog().iter().filter(|a| a.group == group).collect();
    if actions.is_empty() {
        return main_help(ctx);
    }
    let name = words.next().unwrap_or_default();
    if let Some(action) = actions.iter().find(|a| a.name.is_empty() || a.name == name) {
        return action_help(ctx, action);
    }
    let title = ctx
        .tr("cli.help.group_title")
        .replace("{group}", group)
        .replace("{summary}", &group_title(ctx, group));
    let mut lines = vec![title, String::new(), ctx.tr("cli.help.actions")];
    for action in &actions {
        let full = summary(ctx, action);
        let brief = full
            .split(". ")
            .next()
            .unwrap_or_default()
            .trim_end_matches('.');
        let command = usage(ctx, action);
        let command = command.trim_start_matches("chimera ");
        if command.chars().count() > 49 {
            lines.push(format!("  {command}\n      {brief}"));
        } else {
            lines.push(format!("  {command:<50} {brief}"));
        }
    }
    lines.push(String::new());
    lines.push(ctx.tr("cli.help.examples"));
    lines.extend(
        actions
            .iter()
            .filter_map(|a| a.examples.first())
            .map(|e| format!("  {e}")),
    );
    lines.push(String::new());
    lines.push(ctx.tr("cli.help.action_hint").replace("{group}", group));
    lines.join("\n")
}

fn translations(ctx: &Context, prefix: &str, names: &[&str]) -> Value {
    names
        .iter()
        .map(|&name| {
            (
                name.to_owned(),
                Value::String(text(ctx, &format!("{prefix}.{name}"))),
            )
        })
        .collect()
}

fn commands(ctx: &Context, brief: bool) -> Value {
    catalog()
        .iter()
        .map(|a| {
            let mut row = json!({
                "command":a.command(),"level":a.level,"summary":summary(ctx,a),
                "usage":usage(ctx,a),"offline":a.offline,
            });
            if !brief {
                row["group"] = json!(a.group);
                row["action"] = json!(a.name);
                row["ui"] = json!(ui(ctx, a));
                row["examples"] = json!(a.examples);
                row["methods"] = json!(a.methods);
                row["args"] = a
                    .args
                    .iter()
                    .map(|x| {
                        json!({
                            "name": x.name, "label": label(ctx, x), "kind": x.kind,
                            "help": arg_help(ctx, a, x), "optional": optional(x),
                            "flag": x.flag, "choices": x.choices
                        })
                    })
                    .collect();
            }
            row
        })
        .collect()
}
fn layout(ctx: &Context) -> Value {
    LAYOUT
        .iter()
        .map(|[slug, path, kind]| {
            json!({
                "path":path,"kind":kind,"note":text(ctx,&format!("docs.layout.{slug}"))
            })
        })
        .collect()
}
fn output(ctx: &Context) -> Value {
    let mut flags = json!({
        "--json":ctx.tr("docs.flag.json"),"--show-secrets":ctx.tr("docs.flag.show_secrets"),
        "--lang":ctx.tr("docs.flag.lang"),"-h/--help":ctx.tr("docs.flag.help"),
        "--version":ctx.tr("docs.flag.version"),"--root":text(ctx,"docs.flag.root"),
        "--headless":text(ctx,"docs.flag.headless")
    });
    if cfg!(feature = "desktop") {
        flags["--window"] = json!(text(ctx, "docs.flag.window"));
    }
    json!({
        "exit_codes":translations(ctx,"cli.exit",&CODES),
        "json":translations(ctx,"docs.json",&FIELDS),
        "levels":translations(ctx,"cli.level",&LEVELS),
        "secrets":text(ctx,"docs.secrets"),"global_flags":flags
    })
}
fn agent_info(ctx: &Context) -> Value {
    json!({
        "program":{"version":VERSION,"protocol":PROTOCOL},
        "skill_compat":{"min":MIN_SKILL,"max":MAX_SKILL},
        "levels":translations(ctx,"cli.level",&LEVELS),
        "commands":commands(ctx,true),
        "paths":{
            "app_dir":ctx.root.to_string_lossy(),"data_dir":ctx.data.to_string_lossy(),
            "logs_dir":ctx.data.join("logs").to_string_lossy(),
            "config":ctx.root.join("config.json").to_string_lossy(),
            "lists_dir":ctx.root.join("lists").to_string_lossy(),
            "changes_log":ctx.data.join("changes.log").to_string_lossy(),
            "control_file":ctx.data.join("control.json").to_string_lossy(),
        },
        "exit_codes":translations(ctx,"cli.exit",&CODES),
        "docs":{"topics":translations(ctx,"docs.topic",&TOPICS),"command":ctx.tr("docs.agent_command")}
    })
}

pub fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    Ok(match words.as_slice() {
        ["agent-info"] => agent_info(ctx),
        ["docs"] => json!({
            "topics":translations(ctx,"docs.topic",&TOPICS),
            "commands":commands(ctx,false),"layout":layout(ctx),"output":output(ctx)
        }),
        ["docs", "commands"] => commands(ctx, false),
        ["docs", "layout"] => layout(ctx),
        ["docs", "output"] => output(ctx),
        _ => bail!(
            "{}",
            usage(
                ctx,
                catalog()
                    .iter()
                    .find(|a| a.group == "docs")
                    .expect("docs command")
            )
        ),
    })
}

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
fn items(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

pub fn render(ctx: &Context, args: &[String], data: &Value) -> String {
    let mut lines = Vec::new();
    if args.first().is_some_and(|s| s == "agent-info") {
        lines.push(
            ctx.tr("docs.text.info_program")
                .replace("{version}", string(&data["program"]["version"]))
                .replace("{protocol}", &data["program"]["protocol"].to_string()),
        );
        lines.push(
            ctx.tr("docs.text.info_skill")
                .replace("{min}", string(&data["skill_compat"]["min"]))
                .replace("{max}", string(&data["skill_compat"]["max"])),
        );
        lines.push(
            ctx.tr("docs.text.info_commands")
                .replace("{count}", &items(&data["commands"]).len().to_string()),
        );
    } else {
        match args.get(1).map(String::as_str) {
            Some("commands") => {
                let example = ctx.tr("docs.text.example");
                for group in groups() {
                    lines.push(format!("{group} — {}", group_title(ctx, group)));
                    for command in items(data).iter().filter(|row| row["group"] == group) {
                        lines.push(format!("  {}", string(&command["usage"])));
                        lines.push(format!(
                            "      {}  [{}]",
                            string(&command["summary"]),
                            level(ctx, string(&command["level"]))
                        ));
                        for e in items(&command["examples"]).iter().take(2) {
                            lines
                                .push(format!("      {}", example.replace("{example}", string(e))));
                        }
                    }
                    lines.push(String::new());
                }
            }
            Some("layout") => {
                lines.push(ctx.tr("docs.text.layout_intro"));
                lines.push(String::new());
                for entry in items(data) {
                    let kind = ctx.tr(&format!("docs.kind.{}", string(&entry["kind"])));
                    lines.push(format!("{}   [{kind}]", string(&entry["path"])));
                    lines.push(format!("    {}", string(&entry["note"])));
                }
            }
            Some("output") => {
                lines.push(ctx.tr("docs.text.exit_title"));
                for code in CODES {
                    lines.push(format!("  {code}  {}", string(&data["exit_codes"][code])));
                }
                for (field, keys) in [("json", FIELDS.as_slice()), ("levels", LEVELS.as_slice())] {
                    lines.push(String::new());
                    lines.push(ctx.tr(&format!("docs.text.{field}_title")));
                    for &key in keys {
                        lines.push(format!("  {key}  {}", string(&data[field][key])));
                    }
                }
                lines.push(String::new());
                lines.push(
                    ctx.tr("docs.text.secrets")
                        .replace("{text}", string(&data["secrets"])),
                );
                if let Some(flags) = data["global_flags"].as_object() {
                    lines.push(String::new());
                    for (flag, note) in flags {
                        lines.push(format!("  {flag:<16} {}", string(note)));
                    }
                }
            }
            _ => {
                lines.push(
                    ctx.tr("docs.text.index_title")
                        .replace("{version}", VERSION),
                );
                lines.push(String::new());
                for topic in TOPICS {
                    lines.push(format!(
                        "  chimera docs {topic:<9} {}",
                        string(&data["topics"][topic])
                    ));
                }
                lines.push(String::new());
                lines.push(ctx.tr("docs.text.index_hint"));
            }
        }
    }
    lines.join("\n").trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn help_covers_registry_and_rust_modes() {
        let mut ctx = Context::new("unused".into());
        for (lang, heading, example, level_title) in [
            ("ru", "Использование:", "Примеры:", "Уровень:"),
            ("en", "Usage:", "Examples:", "Level:"),
        ] {
            ctx.lang = lang.to_owned();
            let text = help(&ctx, &[]);
            assert!(text.contains(heading));
            assert!(
                text.contains("--headless") && text.contains("--root") && text.contains("--json")
            );
            assert!(!text.contains("--browser"));
            assert_eq!(text.contains("--window"), cfg!(feature = "desktop"));
            assert!(!text.contains("{codes}") && !text.contains("{commands}"));
            for group in groups() {
                assert!(text.contains(group));
                let page = help(&ctx, &words(&format!("help {group}")));
                assert!(page.contains(example), "{group}");
                assert!(page.contains(&format!("chimera {group}")));
            }
            for action in catalog() {
                let page = help(&ctx, &words(&action.command()));
                assert!(page.starts_with(&usage(&ctx, action)));
                assert!(page.contains(level_title) && page.contains(&level(&ctx, &action.level)));
                assert!(page.contains(example));
                assert!(!page.contains("cli.cmd."), "{}", action.command());
            }
        }
        assert!(help(&ctx, &words("winws start")).starts_with("chimera winws start [strategy]"));
        assert!(help(&ctx, &words("lists add")).contains("<domains…>"));
        assert!(help(&ctx, &words("autostart set")).contains("<on|off>"));
        assert!(help(&ctx, &words("tui")).contains("[--simple]"));
    }

    #[test]
    fn localized_topics_have_stable_identifiers_and_complete_json() -> Result<()> {
        let mut ctx = Context::new("unused".into());
        let index = run(&ctx, &words("docs"))?;
        let title = render(&ctx, &words("docs"), &index);
        for topic in TOPICS {
            assert!(title.contains(topic));
            let args = words(&format!("docs {topic}"));
            let data = run(&ctx, &args)?;
            assert_eq!(data, index[topic]);
            let rendered = render(&ctx, &args, &data);
            match topic {
                "commands" => assert!(
                    rendered.contains("пример: chimera winws start")
                        && rendered.contains("изменение системы")
                ),
                "layout" => assert!(
                    rendered.contains("data/control.json   [секрет")
                        && rendered.contains("data/changes.log")
                        && rendered.contains("генерируется")
                ),
                "output" => assert!(
                    rendered.contains("3  Chimera не запущена")
                        && rendered.contains("schema")
                        && rendered.contains("--show-secrets")
                ),
                _ => unreachable!(),
            }
        }
        assert!(run(&ctx, &words("docs missing")).is_err());
        assert_eq!(items(&index["commands"]).len(), catalog().len());
        ctx.lang = "en".into();
        let args = words("docs commands");
        let en = run(&ctx, &args)?;
        let rendered = render(&ctx, &args, &en);
        assert!(rendered.contains("example: chimera winws start"));
        assert!(
            !rendered
                .chars()
                .any(|c| ('\u{0400}'..='\u{04ff}').contains(&c))
        );
        for (ru, en) in items(&index["commands"]).iter().zip(items(&en)) {
            for key in ["command", "level", "examples", "methods", "offline"] {
                assert_eq!(ru[key], en[key]);
            }
            for (p, q) in items(&ru["args"]).iter().zip(items(&en["args"])) {
                assert_eq!(p["name"], q["name"]);
                if !string(&p["name"]).is_ascii() {
                    assert_ne!(p["label"], q["label"]);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn agent_info_reports_paths_without_reading_or_creating_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut ctx = Context::new(root.path().join("install"));
        ctx.data = root.path().join("other");
        ctx.lang = "en".into();
        let args = words("agent-info");
        let info = run(&ctx, &args)?;
        assert_eq!(
            info["program"],
            json!({"version":VERSION,"protocol":PROTOCOL})
        );
        assert_eq!(info["paths"]["config"], json!(ctx.root.join("config.json")));
        assert_eq!(
            info["paths"]["control_file"],
            json!(ctx.data.join("control.json"))
        );
        assert_eq!(info["docs"]["command"], "chimera docs [topic]");
        assert_eq!(info["levels"]["system"], "changes the system");
        assert_eq!(info["exit_codes"]["0"], "success");
        assert_eq!(items(&info["commands"]).len(), catalog().len());
        assert!(render(&ctx, &args, &info).contains("command-line protocol"));
        assert!(!ctx.root.exists() && !ctx.data.exists());
        Ok(())
    }
}
