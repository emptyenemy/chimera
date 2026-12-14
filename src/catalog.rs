use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::sync::LazyLock;

#[derive(Debug, Deserialize)]
pub struct Action {
    pub group: String,
    pub name: String,
    pub level: String,
    pub offline: bool,
    pub methods: Vec<String>,
    pub fixed: Vec<Value>,
    pub args: Vec<Arg>,
    pub examples: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct Arg {
    pub name: String,
    pub slug: String,
    pub kind: String,
    pub optional: bool,
    pub flag: bool,
    pub choices: Vec<String>,
    pub default: Value,
}

impl Action {
    pub fn command(&self) -> String {
        format!("{} {}", self.group, self.name)
            .trim_end()
            .to_owned()
    }
    pub fn key(&self) -> String {
        self.command().replace(' ', ".")
    }
}

pub fn catalog() -> &'static [Action] {
    static TABLE: LazyLock<Vec<Action>> = LazyLock::new(|| {
        serde_json::from_str(include_str!("commands.json"))
            .expect("invalid bundled command registry")
    });
    &TABLE
}

fn value(arg: &Arg, raw: &str) -> Result<String> {
    match arg.kind.as_str() {
        "int" => ensure!(raw.parse::<i64>().is_ok(), "{}: expected integer", arg.slug),
        "bool" => {
            return Ok(match raw.trim().to_lowercase().as_str() {
                "1" | "on" | "yes" | "true" | "да" => "on",
                "0" | "off" | "no" | "false" | "нет" => "off",
                _ => bail!("{}: on|off", arg.slug),
            }
            .into());
        }
        "choice" => ensure!(
            arg.choices.iter().any(|s| s == raw),
            "{}: {}",
            arg.slug,
            arg.choices.join("|")
        ),
        _ => {}
    }
    Ok(raw.to_owned())
}

/// Canonical argv is shared by the terminal client, remote endpoint and desktop.
/// Never echo invalid argument values — they can contain credentials.
pub fn resolve(args: &[String]) -> Result<(&'static Action, Vec<String>)> {
    let Some(group) = args.first() else {
        bail!("chimera --help")
    };
    let mut group_actions = catalog().iter().filter(|a| a.group == *group).peekable();
    ensure!(group_actions.peek().is_some(), "chimera --help");
    let explicit = group_actions
        .clone()
        .find(|a| a.name.is_empty() || args.get(1) == Some(&a.name));
    let (act, skip) = if let Some(action) = explicit {
        (action, if action.name.is_empty() { 1 } else { 2 })
    } else {
        let default = match group.as_str() {
            "check" if args.get(1).is_some_and(|s| !s.starts_with('-')) => "site",
            "fix" => "run",
            _ => bail!("chimera {group} --help"),
        };
        (
            group_actions
                .find(|a| a.name == default)
                .expect("default in catalog"),
            1,
        )
    };
    let mut result = vec![group.clone()];
    if !act.name.is_empty() {
        result.push(act.name.clone());
    }
    if act.group == "lists"
        && act.name == "find"
        && args.len() > skip + 1
        && args[skip..].iter().all(|word| !word.starts_with("--"))
    {
        result.push(args[skip..].join(" "));
        return Ok((act, result));
    }
    let mut remaining = args[skip..].iter();
    let mut flags = Vec::new();
    let mut positional = act.args.iter().filter(|x| !x.flag).peekable();
    let mut variadic = false;
    while let Some(word) = remaining.next() {
        if positional.peek().is_some_and(|a| a.kind == "rest") {
            result.push(word.clone());
            result.extend(remaining.cloned());
            break;
        }
        if let Some(flag) = word.strip_prefix("--") {
            let (name, inline) = flag
                .split_once('=')
                .map_or((flag, None), |(a, b)| (a, Some(b)));
            let Some(param) = act.args.iter().find(|a| a.flag && a.name == name) else {
                bail!("chimera {} --help", act.command())
            };
            flags.push(format!("--{name}"));
            if param.kind == "switch" {
                ensure!(inline.is_none(), "--{name}");
                continue;
            }
            let Some(raw) = inline.or_else(|| remaining.next().map(String::as_str)) else {
                bail!("--{name}: missing value")
            };
            ensure!(!raw.starts_with("--"), "--{name}: missing value");
            flags.push(value(param, raw)?);
        } else {
            let Some(param) = positional.peek() else {
                bail!("chimera {} --help", act.command())
            };
            result.push(value(param, word)?);
            if matches!(param.kind.as_str(), "names" | "names1") {
                variadic = true;
            } else {
                positional.next();
            }
        }
    }
    for p in positional {
        ensure!(
            p.optional
                || matches!(p.kind.as_str(), "rest" | "names")
                || (variadic && p.kind == "names1"),
            "chimera {} <{}>",
            act.command(),
            p.slug
        );
    }
    result.extend(flags);
    Ok((act, result))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(words: &str) -> Result<Vec<String>> {
        Ok(resolve(&shell_words::split(words)?)?.1)
    }
    #[test]
    fn canonical_arguments() {
        assert_eq!(
            parse("lists find YouTube Music").unwrap(),
            ["lists", "find", "YouTube Music"]
        );
        assert!(parse("lists find YouTube --bad").is_err());
        assert!(parse("check --only=local foo").is_err());
        assert_eq!(
            parse("check foo --only=local").unwrap(),
            ["check", "site", "foo", "--only", "local"]
        );
        assert_eq!(parse("fix --smart").unwrap(), ["fix", "run", "--smart"]);
        assert_eq!(
            parse("lists save --file - a").unwrap(),
            ["lists", "save", "a", "--file", "-"]
        );
        assert_eq!(
            parse("service install --dry-run").unwrap(),
            ["service", "install", "--dry-run"]
        );
        assert_eq!(parse("proxy ipv6 да").unwrap(), ["proxy", "ipv6", "on"]);
        for bad in [
            "lists add games",
            "proxy ipv6 never",
            "lists delete x y",
            "logs tg --tail txt",
            "tg state --foo",
            "proxy mode invalid",
            "dns trial --seconds",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn unique_commands() {
        let mut keys = std::collections::HashSet::new();
        for action in catalog() {
            assert!(keys.insert(action.key()));
        }
        assert_eq!(keys.len(), 150);
    }
}
