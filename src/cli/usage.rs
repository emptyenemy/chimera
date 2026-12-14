//! CLI entry policy. Do not initialize a windowing toolkit to detect a display.
use crate::{Context, catalog, docs};
use anyhow::Error;
use serde_json::json;
use std::io::IsTerminal;

fn set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|s| !s.is_empty())
}

pub(super) fn graphical_session() -> bool {
    !cfg!(target_os = "linux")
        || ["DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET"]
            .into_iter()
            .any(set)
}

pub(super) fn default_window() -> bool {
    // An SSH command can have DISPLAY through X11 forwarding.
    cfg!(feature = "desktop")
        && graphical_session()
        && ![
            "SSH_CONNECTION",
            "SSH_CLIENT",
            "SSH_TTY",
            "SSH_ORIGINAL_COMMAND",
        ]
        .into_iter()
        .any(set)
}

pub(super) fn help(ctx: &Context, args: &[String], as_json: bool) {
    let help = docs::help(ctx, args);
    if as_json {
        let reply = json!({
            "schema": 1, "ok": true, "command": "help", "level": "read",
            "data": {"version": crate::VERSION, "lang": ctx.lang, "help": help}
        });
        super::emit(&reply.to_string(), false);
    } else if std::io::stdout().is_terminal()
        && !set("NO_COLOR")
        && !std::env::var("TERM").is_ok_and(|v| v == "dumb")
    {
        use crossterm::style::{Color, Stylize};
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        for line in help.lines() {
            let line = crate::tui::clean(line);
            let result = if !line.is_empty() && !line.starts_with(' ') {
                writeln!(
                    out,
                    "{}",
                    line.with(Color::Rgb {
                        r: 129,
                        g: 140,
                        b: 248
                    })
                    .bold()
                )
            } else {
                writeln!(out, "{line}")
            };
            if result.is_err() {
                break;
            }
        }
    } else {
        super::emit(&help, false);
    }
}

pub(super) fn interactive_json(ctx: &Context, mode: &str) -> i32 {
    let error = if ctx.lang == "en" {
        anyhow::anyhow!(
            "{mode} cannot run with --json. Use chimera start --json or chimera status --json."
        )
    } else {
        anyhow::anyhow!(
            "Режим {mode} несовместим с --json. Используйте chimera start --json или chimera status --json."
        )
    };
    super::fail(ctx, true, mode, 2, error)
}

// Only compare command names. Never quote an unrecognized token or the user's
// invocation: even the first argument can contain a pasted subscription link.
fn close_name(input: &str, name: &str) -> bool {
    let (a, b) = (input.as_bytes(), name.as_bytes());
    if !input.is_ascii() || a.len() < 2 || a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let i = a
        .iter()
        .zip(b)
        .take_while(|(x, y)| x.eq_ignore_ascii_case(y))
        .count();
    let (x, y) = (&a[i..], &b[i..]);
    match x.len().cmp(&y.len()) {
        std::cmp::Ordering::Less => x.eq_ignore_ascii_case(&y[1..]),
        std::cmp::Ordering::Greater => x[1..].eq_ignore_ascii_case(y),
        std::cmp::Ordering::Equal => {
            x.is_empty()
                || x[1..].eq_ignore_ascii_case(&y[1..])
                || (x.len() >= 2
                    && x[0].eq_ignore_ascii_case(&y[1])
                    && x[1].eq_ignore_ascii_case(&y[0])
                    && x[2..].eq_ignore_ascii_case(&y[2..]))
        }
    }
}

fn suggestion(args: &[String]) -> Option<String> {
    let group = args.first()?;
    let actions = catalog();
    let candidates: std::collections::BTreeSet<_> = if actions.iter().any(|a| a.group == *group) {
        let name = args.get(1)?;
        if name.starts_with('-')
            || actions
                .iter()
                .any(|a| a.group == *group && (a.name.is_empty() || a.name == *name))
        {
            return None;
        }
        actions
            .iter()
            .filter(|a| a.group == *group && close_name(name, &a.name))
            .map(|a| a.command())
            .collect()
    } else {
        actions
            .iter()
            .filter(|a| close_name(group, &a.group))
            .map(|a| a.group.clone())
            .collect()
    };
    if candidates.len() == 1 {
        candidates.into_iter().next()
    } else {
        None
    }
}

pub(super) fn parse_error(ctx: &Context, args: &[String], error: Error) -> Error {
    if let Some(name) = suggestion(args) {
        if ctx.lang == "en" {
            anyhow::anyhow!(
                "Unknown command. Did you mean chimera {name}? See chimera {name} --help."
            )
        } else {
            anyhow::anyhow!(
                "Неизвестная команда. Возможно, имелось в виду chimera {name}? Справка — chimera {name} --help."
            )
        }
    } else if error.to_string() == "chimera --help" {
        if ctx.lang == "en" {
            anyhow::anyhow!("Unknown command. Run chimera --help to list commands.")
        } else {
            anyhow::anyhow!("Неизвестная команда. Список команд — chimera --help.")
        }
    } else {
        error
    }
}
