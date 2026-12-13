//! Commands are tokenized, never passed to a shell. Backslashes are literal
//! so that quoted native Windows file names survive the round trip.
use super::{editor::Buffer, *};
use anyhow::{bail, ensure};
use regex::Regex;
use std::collections::VecDeque;
use std::sync::LazyLock;

pub(super) fn sensitive(s: &str) -> bool {
    static CHECK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:proxy\s+link|tg\s+advanced)\b|--s(?:e(?:c(?:r(?:e(?:t)?)?)?)?)?(?:\s|=|$)|://|(?:password|token|secret|uuid)\s*[:=]").unwrap()
    });
    CHECK.is_match(&s.replace(['\'', '"'], ""))
}

fn split(ctx: &Context, s: &str) -> Result<Vec<String>> {
    let mut list = Vec::new();
    let mut part = String::new();
    let mut quote = None;
    let mut active = false;
    for c in s.trim_start_matches([' ', ':']).chars() {
        ensure!(
            !c.is_control() || c == '\t',
            "{}",
            tr(ctx, "console.invalid_input")
        );
        if quote == Some(c) {
            quote = None
        } else if quote.is_some() {
            part.push(c)
        } else if matches!(c, '"' | '\'') {
            quote = Some(c);
            active = true
        } else if c.is_whitespace() {
            if active {
                list.push(std::mem::take(&mut part));
                active = false
            }
        } else {
            part.push(c);
            active = true
        }
    }
    ensure!(quote.is_none(), "{}", tr(ctx, "console.quote_error"));
    if active {
        list.push(part)
    }
    Ok(list)
}

pub(super) struct Invocation {
    pub args: Vec<String>,
    pub lang: String,
    pub json: bool,
    pub help: bool,
    pub name: String,
    pub level: String,
    pub hidden: bool,
}
impl Invocation {
    pub fn parse(ctx: &Context, input: &str) -> Result<Self> {
        let mut words = split(ctx, input)?;
        if words
            .first()
            .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "chimera" | "chimera.exe"))
        {
            words.remove(0);
        }
        let mut argv = Vec::new();
        let mut lang = ctx.lang.clone();
        let mut json = false;
        let mut iter = words.into_iter();
        while let Some(word) = iter.next() {
            match word.as_str() {
                "|" | "||" | "&" | "&&" | ";" | ">" | ">>" | "<" | "2>" | "2>>" => {
                    bail!("{}", tr(ctx, "console.no_operators"))
                }
                "--show-secrets" => bail!("{}", tr(ctx, "console.hidden_secrets")),
                "--json" => json = true,
                "--lang" => lang = iter.next().unwrap_or_default(),
                s if s.starts_with("--lang=") => lang = s[7..].to_string(),
                _ => argv.push(word),
            }
        }
        ensure!(matches!(lang.as_str(), "ru" | "en"), "--lang ru | en");
        if argv.first().is_some_and(|s| s == "--version") {
            argv[0] = "version".into()
        }
        let hidden = sensitive(input) || sensitive(&argv.join(" "));
        if argv.is_empty()
            || argv[0] == "help"
            || argv.iter().any(|a| matches!(a.as_str(), "-h" | "--help"))
        {
            return Ok(Self {
                args: argv,
                lang,
                json,
                help: true,
                name: "help".into(),
                level: "read".into(),
                hidden,
            });
        }
        let (action, arguments) = crate::resolve(&argv)?;
        let name = action.command();
        ensure!(
            !matches!(
                name.as_str(),
                "tui" | "service" | "start" | "stop" | "restart" | "path add" | "path remove"
            ),
            "{}",
            label(ctx, "console.standalone", &[("command", &name)])
        );
        ensure!(
            name != "lists save"
                || arguments
                    .iter()
                    .any(|v| v == "--file" || v.starts_with("--file=")),
            "{}",
            tr(ctx, "console.editor_hint")
        );
        ensure!(
            !arguments.iter().any(|s| s == "-" || s == "--file=-"),
            "{}",
            tr(ctx, "console.no_stdin")
        );
        Ok(Self {
            args: arguments,
            lang,
            json,
            help: false,
            name,
            level: action.level.clone(),
            hidden,
        })
    }
    pub fn run(&self, ctx: &Context) -> Result<String> {
        let mut ctx = ctx.clone();
        ctx.lang.clone_from(&self.lang);
        if self.help {
            return Ok(crate::help(&ctx, &self.args));
        }
        let result = command(&ctx, &self.args)?;
        if self.hidden {
            return Ok(tr(&ctx, "console.done"));
        }
        let (action, _) = crate::resolve(&self.args)?;
        if self.json {
            let value = serde_json::json!({"schema":1,"command":self.name,"level":self.level,"data":result,"ok":crate::cli::succeeded(action,&result)});
            Ok(serde_json::to_string_pretty(&value)?)
        } else {
            Ok(crate::cli::human(&ctx, action, &self.args, &result))
        }
    }
}

pub(super) fn render(value: &Value) -> String {
    match value {
        Value::Array(values) => values.iter().map(render).collect::<Vec<_>>().join("\n"),
        Value::Object(map) => map
            .iter()
            .map(|(key, v)| {
                let text = render(v);
                if text.contains('\n') {
                    format!("{key}\n  {}", text.replace('\n', "\n  "))
                } else {
                    format!("{key}  {text}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => "—".into(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

#[derive(Default)]
pub(super) struct Console {
    pub input: Buffer,
    pub output: VecDeque<String>,
    pub focus_output: bool,
    pub masked: bool,
    history: VecDeque<String>,
    position: usize,
    draft: String,
}
impl Console {
    pub fn input_changed(&mut self) {
        self.masked = !self.input.text.is_empty() && (self.masked || sensitive(&self.input.text));
    }
    pub fn emit(&mut self, lines: &str) {
        for line in lines.lines() {
            self.output.push_back(clean(line));
            if self.output.len() > 1000 {
                self.output.pop_front();
            }
        }
    }
    pub fn remember(&mut self, value: String) {
        if !value.is_empty() && !sensitive(&value) && self.history.back() != Some(&value) {
            self.history.push_back(value);
            if self.history.len() > 100 {
                self.history.pop_front();
            }
        }
        self.position = self.history.len();
        self.draft.clear()
    }
    pub fn recall(&mut self, up: bool) {
        if self.position == self.history.len() {
            self.draft = if self.masked || sensitive(&self.input.text) {
                String::new()
            } else {
                self.input.text.clone()
            }
        }
        self.position = if up {
            self.position.saturating_sub(1)
        } else {
            (self.position + 1).min(self.history.len())
        };
        self.masked = false;
        self.input = Buffer::new(
            self.history
                .get(self.position)
                .unwrap_or(&self.draft)
                .clone(),
        )
    }
    pub fn submit(&mut self, ctx: &Context) -> Result<Option<Invocation>> {
        let text = self
            .input
            .text
            .trim()
            .trim_start_matches(':')
            .trim()
            .to_owned();
        let mut inv = None;
        match text.as_str() {
            "clear" => self.output.clear(),
            "history" => self.emit(
                &self
                    .history
                    .iter()
                    .enumerate()
                    .map(|(i, s)| format!("{}. {s}", i + 1))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            "" => {}
            _ => {
                let mut command = Invocation::parse(ctx, &text).map_err(|e| {
                    if self.masked || sensitive(&text) {
                        anyhow::anyhow!(tr(ctx, "console.sensitive_error"))
                    } else {
                        e
                    }
                })?;
                command.hidden |= self.masked;
                if !command.hidden {
                    self.remember(text);
                }
                self.emit(&format!(": {}", command.name));
                inv = Some(command);
            }
        }
        self.masked = false;
        self.input = Buffer::default();
        Ok(inv)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_shell_no_recursion_no_stdin() {
        let ctx = Context::new(".".into());
        for cmd in [
            "tui",
            "start",
            "service status",
            "proxy mode 'pac",
            "lists save x",
            "proxy link -",
            "status | cat",
            "status --show-secrets",
            "status\x1b[2J",
        ] {
            assert!(Invocation::parse(&ctx, cmd).is_err(), "{cmd}");
        }
        let c = Invocation::parse(&ctx, ": Chimera.exe proxy mode split --lang=en --json").unwrap();
        assert_eq!(c.args, ["proxy", "mode", "split"]);
        assert_eq!(c.lang, "en");
        assert!(c.json);
        let c = Invocation::parse(
            &ctx,
            r#"lists save example --file "D:\Files Here\test.txt""#,
        )
        .unwrap();
        assert_eq!(c.args.last().unwrap(), r"D:\Files Here\test.txt");
    }
    #[test]
    fn history_preserves_draft_without_secrets() {
        let mut c = Console::default();
        for cmd in [
            "status",
            "status",
            "tg config '--sec=test'",
            "tg advanced key=x",
            "proxy link test",
            "unknown://s",
            "logs tg",
        ] {
            c.remember(cmd.into());
        }
        assert_eq!(c.history.len(), 2);
        c.input = Buffer::new("draft".into());
        c.recall(true);
        assert_eq!(c.input.text, "logs tg");
        c.recall(false);
        assert_eq!(c.input.text, "draft");
    }
}
