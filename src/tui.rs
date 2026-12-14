//! Keyboard clients. Neither client owns the networking modules; only the
//! resident host does. All commands go through the ordinary CLI dispatcher.
mod console;
mod editor;
mod menu;
mod screen;
mod simple;
mod state;

use crate::Context;
use anyhow::Result;
use serde_json::Value;
use std::io::{self, IsTerminal};

fn args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

fn items(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

fn names(v: &Value) -> Vec<String> {
    items(v)
        .iter()
        .filter_map(|s| s.as_str().map(str::to_owned))
        .collect()
}

fn tr(ctx: &Context, key: &str) -> String {
    ctx.tr(&format!("tui.{key}"))
}

fn label(ctx: &Context, key: &str, values: &[(&str, &str)]) -> String {
    values.iter().fold(tr(ctx, key), |line, (name, value)| {
        line.replace(&format!("{{{name}}}"), value)
    })
}

// Never allow arbitrary control sequences from configuration, logs or
// network diagnostics to reach the terminal (including OSC 52).
pub(crate) fn clean(line: &str) -> String {
    line.chars()
        .filter(|c| {
            !c.is_control() && !matches!(*c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
        .collect()
}

fn command(ctx: &Context, parts: &[String]) -> Result<Value> {
    crate::cli::execute(ctx, parts)
}

fn fullscreen_available(stdin: bool, stdout: bool, term: Option<&str>) -> bool {
    stdin && stdout && !term.is_some_and(|v| v.eq_ignore_ascii_case("dumb"))
}

pub fn run(ctx: &Context, argv: &[String]) -> Result<Value> {
    let mut ctx = ctx.clone();
    ctx.show_secrets = false;
    if !argv.iter().any(|a| a == "--simple") {
        let stdin = io::stdin().is_terminal();
        let stdout = io::stdout().is_terminal();
        if fullscreen_available(stdin, stdout, std::env::var("TERM").ok().as_deref()) {
            match screen::Terminal::enter() {
                Ok(mut term) => {
                    term.run(&ctx)?;
                    return Ok(Value::Null);
                }
                Err(err) => eprintln!(
                    "{}",
                    label(
                        &ctx,
                        "launch.the_full_screen_interface_could_not_start_starti",
                        &[("p0", "terminal"), ("p1", &err.to_string())]
                    )
                ),
            }
        } else if !stdin || !stdout {
            eprintln!(
                "{}",
                tr(
                    &ctx,
                    "launch.the_full_screen_interface_needs_an_interactive_t"
                )
            );
        }
    }
    simple::menu(&ctx, io::stdin().lock(), io::stdout().lock(), |parts| {
        match command(&ctx, parts) {
            // Merely opening the simple menu should not start a host.
            Err(e) if parts[0] != "status" && e.to_string() == "cli.err.not_running" => {
                command(&ctx, &args(&["start"]))?;
                command(&ctx, parts)
            }
            result => result,
        }
    })?;
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fullscreen_needs_both_ttys_and_a_capable_terminal() {
        assert!(fullscreen_available(true, true, Some("xterm-256color")));
        assert!(fullscreen_available(true, true, None));
        assert!(!fullscreen_available(true, true, Some("dumb")));
        assert!(!fullscreen_available(true, false, Some("xterm")));
        assert!(!fullscreen_available(false, true, Some("xterm")));
    }
}
