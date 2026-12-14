//! Localized CLI help and machine-readable documentation from the same
//! command definitions used by the argument parser. Never opens runtime files.
use crate::{Action, Arg, Context, PROTOCOL, VERSION, catalog};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::io::IsTerminal;
use std::sync::LazyLock;
use unicode_width::UnicodeWidthStr;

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

// Keep presentation wrapping out of the usage strings exposed to agents.
fn help_width() -> usize {
    let tty = std::io::stdout().is_terminal();
    let detected = tty.then(|| crossterm::terminal::size().ok()).flatten();
    detected
        .map(|(cols, _)| usize::from(cols))
        .or_else(|| std::env::var("COLUMNS").ok()?.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(80)
        .clamp(36, 120)
}

fn localized<'a>(ctx: &Context, ru: &'a str, en: &'a str) -> &'a str {
    if ctx.lang == "en" { en } else { ru }
}

struct Help {
    width: usize,
    lines: Vec<String>,
}

impl Help {
    fn new(width: usize) -> Self {
        Self {
            width,
            lines: Vec::new(),
        }
    }

    fn line(&mut self, text: &str) {
        self.row("", text);
    }

    fn heading(&mut self, title: &str) {
        self.lines.push(String::new());
        self.line(title);
    }

    fn row(&mut self, prefix: &str, text: &str) {
        let indent = prefix.width();
        let mut line = prefix.to_string();
        for word in text.split_whitespace() {
            let space = !line.ends_with(' ') && !line.is_empty();
            if line.width() + usize::from(space) + word.width() > self.width
                && !line.trim().is_empty()
            {
                self.lines.push(line.trim_end().to_owned());
                line = " ".repeat(if indent + word.width() <= self.width {
                    indent
                } else {
                    2
                });
            } else if space {
                line.push(' ');
            }
            line.push_str(word);
        }
        self.lines.push(line.trim_end().to_owned());
    }

    fn entry(&mut self, name: &str, pad: usize, detail: &str) {
        let pad = pad.max(name.width());
        let padding = " ".repeat(pad - name.width());
        self.row(&format!("  {name}{padding}  "), detail);
    }

    fn example(&mut self, command: &str) {
        // Keep one logical command per line so quotes and pipelines survive
        // copy/paste. Terminals soft-wrap long examples at the right edge.
        self.lines.push(format!("  {command}"));
    }

    fn finish(self) -> String {
        self.lines.join("\n")
    }
}

fn help_summary(ctx: &Context, action: &Action) -> String {
    let (ru, en) = match action.key().as_str() {
        "fix.run" => (
            "Проверить DNS, hosts, zapret и прокси по очереди. Для диагностики без изменений используйте chimera fix check.",
            "Try DNS, hosts, zapret and proxy in order. Use chimera fix check to test without making changes.",
        ),
        "tui" => (
            "Стрелки выбирают пункт, Enter выполняет действие, Esc возвращает в меню, Q закрывает его. Для SSH используйте ssh -t host chimera tui. При TERM=dumb откроется простое меню с номерами. NO_COLOR=1 отключает цвет.",
            "Use the arrow keys to select, Enter to run, Esc to go back and Q to quit. Over SSH use ssh -t host chimera tui. TERM=dumb selects the numbered menu. NO_COLOR=1 disables colors.",
        ),
        _ => return summary(ctx, action),
    };
    localized(ctx, ru, en).to_owned()
}

fn action_help(ctx: &Context, action: &Action, width: usize) -> String {
    let mut page = Help::new(width);
    page.lines.push(usage(ctx, action));
    page.heading(&help_summary(ctx, action));
    if !action.args.is_empty() {
        page.heading(&ctx.tr("cli.help.params"));
        let arguments = action
            .args
            .iter()
            .map(|arg| {
                let name = if arg.flag {
                    format!("--{}", arg.name)
                } else {
                    label(ctx, arg)
                };
                let mut note = arg_help(ctx, action, arg);
                if arg.kind == "choice" && !arg.choices.is_empty() && !arg.flag {
                    note.push_str(&format!(" ({})", arg.choices.join(", ")));
                }
                (name, note)
            })
            .collect::<Vec<_>>();
        let pad = arguments
            .iter()
            .map(|(name, _)| name.width())
            .max()
            .unwrap_or(0);
        for (name, note) in arguments {
            page.entry(&name, pad, &note);
        }
    }
    page.heading(
        &ctx.tr("cli.help.level")
            .replace("{level}", &level(ctx, &action.level)),
    );
    if !action.offline && !crate::cli::local_only(std::slice::from_ref(&action.group)) {
        page.line(localized(
            ctx,
            "Нужна запущенная Chimera. Запуск в фоне — chimera start",
            "Requires a running instance. Start it with chimera start",
        ));
    }
    page.line(&ctx.tr("cli.help.ui").replace("{ui}", &ui(ctx, action)));
    if !action.examples.is_empty() {
        page.heading(&ctx.tr("cli.help.examples"));
        for example in &action.examples {
            page.example(example);
        }
    }
    page.finish()
}

fn main_help(ctx: &Context, width: usize) -> String {
    let t = |ru, en| localized(ctx, ru, en);
    let mut page = Help::new(width);
    page.line(&format!("Chimera {VERSION}"));
    page.line(t(
        "Использование: chimera <команда> [действие] [параметры]",
        "Usage: chimera <command> [action] [options]",
    ));
    page.heading(t("Быстрый старт", "Quick start"));
    for (command, detail) in [
        (
            "chimera start",
            t("Запустить в фоне", "Start in the background"),
        ),
        (
            "chimera status",
            t("Состояние модулей", "Show module status"),
        ),
        (
            "chimera lists find whatsapp",
            t("Найти домены без сети", "Find domains offline"),
        ),
        (
            "chimera fix check youtube",
            t("Проверить без изменений", "Check without changes"),
        ),
        (
            "chimera lists --help",
            t("Действия и примеры", "See actions and examples"),
        ),
    ] {
        page.entry(command, 27, detail);
    }
    page.heading(t("Терминал и SSH", "Terminal and SSH"));
    for (command, detail) in [
        ("chimera tui", t("Интерактивное меню", "Interactive menu")),
        (
            "chimera tui --simple",
            t("Номера (TERM=dumb)", "Numbered menu (TERM=dumb)"),
        ),
        (
            "ssh -t host chimera tui",
            t("Удалённое меню с TTY", "Remote menu with a TTY"),
        ),
        (
            "ssh host chimera status --json",
            t("Для скриптов без TTY", "Script output without TTY"),
        ),
        (
            "chimera --headless",
            t("В терминале без окна", "Run in the foreground"),
        ),
        (
            "chimera agent-info --json",
            t("Версия, команды и пути", "Version, commands, paths"),
        ),
    ] {
        page.entry(command, 30, detail);
    }
    if cfg!(feature = "desktop") {
        page.entry(
            "chimera --window",
            30,
            t("Открыть окно Chimera", "Open the Chimera window"),
        );
        page.entry(
            "chimera --tray",
            30,
            t("Запустить в трее", "Start in the system tray"),
        );
    }
    page.heading(t("Команды", "Commands"));
    let mut remaining = groups();
    for (title, names) in [
        (
            t("Управление", "Process"),
            "start status stop restart panic service",
        ),
        (
            t("Диагностика", "Diagnostics"),
            "check explain doctor logs fix trial",
        ),
        (
            t("Сеть", "Network"),
            "lists winws proxy tg hosts dns providers",
        ),
        (
            t("Настройки", "Settings"),
            "config lang path autostart discord",
        ),
        (t("Обновления", "Updates"), "update components sources data"),
        (t("Информация", "Reference"), "tui version docs agent-info"),
    ] {
        let selected = names
            .split_whitespace()
            .filter(|n| remaining.contains(n))
            .collect::<Vec<_>>();
        remaining.retain(|n| !selected.contains(n));
        if !selected.is_empty() {
            page.entry(title, 11, &selected.join(" "));
        }
    }
    if !remaining.is_empty() {
        page.entry(t("Другие", "Other"), 11, &remaining.join(" "));
    }
    page.heading(t("Общие параметры", "Global options"));
    for (flag, note) in [
        (
            t("--root <путь>", "--root <dir>"),
            t(
                "Папка профиля с config.json и lists/",
                "Profile directory for config and lists",
            ),
        ),
        (
            "--lang ru|en",
            t(
                "Язык вывода для этой команды",
                "Output language for this invocation",
            ),
        ),
        (
            "--json",
            t("Один JSON-документ в stdout", "One JSON document on stdout"),
        ),
        (
            "--show-secrets",
            t(
                "Показать скрытые ссылки и ключи",
                "Reveal masked links and keys",
            ),
        ),
        ("-h, --help", t("Справка по команде", "Help for a command")),
        (
            "--version",
            t(
                "Версия программы и протокола",
                "Program and protocol versions",
            ),
        ),
    ] {
        page.entry(flag, 14, note);
    }
    page.heading(t("Коды возврата", "Exit codes"));
    page.row(
        "  ",
        t(
            "0 успех · 1 ошибка · 2 неверные аргументы · 3 нет связи",
            "0 success · 1 error · 2 usage · 3 no connection",
        ),
    );
    page.entry(
        "chimera docs output",
        19,
        t("Формат JSON и коды возврата", "JSON format and exit codes"),
    );
    page.finish()
}

pub fn help(ctx: &Context, args: &[String]) -> String {
    help_at(ctx, args, help_width())
}

fn help_at(ctx: &Context, args: &[String], width: usize) -> String {
    let mut words = args
        .iter()
        .map(String::as_str)
        .filter(|s| !matches!(*s, "help" | "-h" | "--help"));
    let Some(group) = words.next() else {
        return main_help(ctx, width);
    };
    let actions: Vec<_> = catalog().iter().filter(|a| a.group == group).collect();
    if actions.is_empty() {
        return main_help(ctx, width);
    }
    let name = words.next().unwrap_or_default();
    if let Some(action) = actions.iter().find(|a| a.name.is_empty() || a.name == name) {
        return action_help(ctx, action, width);
    }
    let mut page = Help::new(width);
    let title = ctx
        .tr("cli.help.group_title")
        .replace("{group}", group)
        .replace("{summary}", &group_title(ctx, group));
    page.line(&title);
    page.heading(&ctx.tr("cli.help.actions"));
    let pad = actions.iter().map(|a| a.name.width()).max().unwrap_or(0);
    for action in &actions {
        let full = help_summary(ctx, action);
        let brief = full
            .split(". ")
            .next()
            .unwrap_or_default()
            .trim_end_matches('.');
        page.entry(&action.name, pad, brief);
    }
    // Prefer short, read-only examples for discovery. The action page retains
    // every example verbatim, including shell quoting and pipelines.
    let mut examples = actions
        .iter()
        .filter_map(|a| {
            a.examples
                .iter()
                .find(|line| line.width() + 2 <= width)
                .map(|line| (a.level != "read", line))
        })
        .collect::<Vec<_>>();
    examples.sort_by_key(|(writes, _)| *writes);
    if !examples.is_empty() {
        page.heading(&ctx.tr("cli.help.examples"));
    }
    for (_, example) in examples.into_iter().take(3) {
        page.example(example);
    }
    page.heading(&ctx.tr("cli.help.action_hint").replace("{group}", group));
    page.finish()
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
    fn ssh_help_fits_small_terminals_and_covers_each_command() {
        let mut ctx = Context::new("unused".into());
        for lang in ["ru", "en"] {
            ctx.lang = lang.into();
            for width in [60, 80, 120] {
                let overview = help_at(&ctx, &[], width);
                for hint in [
                    "chimera start",
                    "chimera status --json",
                    "ssh -t host chimera tui",
                    "chimera tui --simple",
                    "chimera agent-info --json",
                    "chimera docs output",
                ] {
                    assert!(
                        overview.contains(hint),
                        "{hint} missing in {lang} at width {width}"
                    );
                }
                let tui = help_at(&ctx, &words("tui"), width);
                assert!(tui.contains("NO_COLOR=1") && tui.contains("TERM=dumb"));
                assert_eq!(overview.contains("--tray"), cfg!(feature = "desktop"));
                assert!(overview.lines().all(|l| l.width() <= width));
                for group in groups() {
                    assert!(overview.split_whitespace().any(|w| w == group), "{group}");
                    let actions: Vec<_> = catalog()
                        .iter()
                        .filter(|a| a.group == group && !a.name.is_empty())
                        .collect();
                    if actions.is_empty() {
                        continue;
                    }
                    let page = help_at(&ctx, &words(group), width);
                    for l in page.lines() {
                        assert!(l.width() <= width, "{lang} {group} {width} {l}");
                    }
                    for action in actions {
                        assert!(
                            page.lines()
                                .any(|l| l.split_whitespace().next() == Some(&action.name)),
                            "{}",
                            action.command()
                        );
                        let detail = help_at(&ctx, &words(&action.command()), width);
                        for example in &action.examples {
                            assert!(detail.lines().any(|s| s.trim() == example), "{example}");
                        }
                    }
                }
            }
        }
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
