//! Line-oriented menu, also usable on dumb terminals and redirected streams.
use super::*;
use std::io::{BufRead, Write};

fn pick<'a, T>(slice: &'a [T], answer: &str) -> Option<&'a T> {
    slice.get(answer.parse::<usize>().ok()?.checked_sub(1)?)
}

fn ask(input: &mut impl BufRead, out: &mut impl Write, prompt: &str) -> io::Result<String> {
    write!(out, "{prompt}")?;
    out.flush()?;
    let mut s = String::new();
    if input.read_line(&mut s)? == 0 {
        return Ok(String::new());
    }
    Ok(s.trim().to_owned())
}

pub(super) fn menu(
    ctx: &Context,
    mut input: impl BufRead,
    mut out: impl Write,
    mut call: impl FnMut(&[String]) -> Result<Value>,
) -> Result<()> {
    let t = |key: &str| tr(ctx, &format!("app.{key}"));
    let invalid = |out: &mut dyn Write| writeln!(out, "{}", t("invalid_number"));
    let sections = ["winws", "proxy", "tg", "hosts", "dns"];
    let labels = [
        "winws",
        &t("proxy_sing_box"),
        &t("telegram_proxy"),
        "Hosts",
        "DNS",
    ];
    let mut section = None;
    loop {
        let Some(index): Option<usize> = section else {
            writeln!(out, "\n=== CHIMERA ===")?;
            let status = call(&args(&["status"])).unwrap_or_else(|e| {
                let _ = writeln!(
                    out,
                    "{}",
                    clean(&crate::diagnostics::mask(&ctx.tr(&e.to_string())))
                );
                Value::Null
            });
            for (i, key) in sections.iter().enumerate() {
                let flag = &status[*key][if *key == "hosts" {
                    "enabled"
                } else {
                    "running"
                }];
                let mark = match flag.as_bool() {
                    Some(true) => "[+]",
                    Some(false) => "[-]",
                    None => "   ",
                };
                writeln!(out, "{}) {mark} {}", i + 1, labels[i])?;
            }
            writeln!(out, "0) {}", t("quit"))?;
            let a = ask(&mut input, &mut out, &t("choice"))?;
            if a == "0" || a.is_empty() {
                break;
            }
            section = (1..=sections.len())
                .find(|i| i.to_string() == a)
                .map(|i| i - 1);
            if section.is_none() {
                invalid(&mut out)?
            }
            continue;
        };
        let group = sections[index];
        let st = match call(&args(&[group, "state"])) {
            Ok(st) => st,
            Err(e) => {
                writeln!(out, "{}", crate::diagnostics::mask(&ctx.tr(&e.to_string())))?;
                section = None;
                continue;
            }
        };
        let enabled = st["enabled"] == true;
        let h2 = st["cfproxy_h2_media"] != false;
        writeln!(out, "\n=== {} ===", labels[index])?;
        if group == "dns" {
            for (i, a) in items(&st["adapters"]).iter().enumerate() {
                writeln!(
                    out,
                    "{}) {} · DNS {}",
                    i + 1,
                    clean(string(&a["name"])),
                    clean(&names(&a["dns"]).join(", "))
                )?;
            }
        } else if group == "hosts" {
            writeln!(out, "{}", t(if enabled { "1_disable" } else { "1_enable" }))?;
        } else {
            let mode = string(if group == "winws" {
                &st["current"]
            } else {
                &st["mode"]
            });
            writeln!(
                out,
                "{}  {}",
                t(if st["running"] == true {
                    "running"
                } else {
                    "stopped"
                }),
                clean(mode)
            )?;
            writeln!(
                out,
                "{}\n{}",
                t(if group == "winws" {
                    "1_start_a_strategy_search_by_substring"
                } else {
                    "1_start"
                }),
                t("2_stop")
            )?;
            if group == "proxy" {
                writeln!(out, "{}\n{}", t("3_switch_pac_tun_mode"), t("4_log_tail"))?;
            } else {
                writeln!(out, "{}", t("3_log_tail"))?;
            }
            if group == "tg" {
                writeln!(
                    out,
                    "4) {}\n5) Telegram URL",
                    tr(ctx, if h2 { "tg.h2.off" } else { "tg.h2.on" })
                )?;
            }
        }
        writeln!(out, "{}", t("0_back"))?;
        let a = ask(&mut input, &mut out, &t("choice"))?;
        let cmd = match (group, a.as_str()) {
            (_, "0" | "") => {
                section = None;
                continue;
            }
            ("winws", "1") => {
                let q = ask(
                    &mut input,
                    &mut out,
                    &t("search_by_substring_enter_to_show_all"),
                )?
                .to_lowercase();
                let mut ids = Vec::new();
                for s in items(&st["strategies"]) {
                    let id = string(&s["id"]);
                    let description = s["desc"].as_str().unwrap_or(string(&s["name"]));
                    if format!("{id} {description}").to_lowercase().contains(&q) {
                        ids.push(id);
                        writeln!(
                            out,
                            "{}) {}",
                            ids.len(),
                            clean(&format!("{id} · {description}"))
                        )?;
                    }
                }
                if ids.is_empty() {
                    writeln!(out, "{}", t("nothing_found"))?;
                    continue;
                }
                let nr = ask(&mut input, &mut out, &t("strategy_number_enter_to_cancel"))?;
                if nr.is_empty() {
                    continue;
                }
                let Some(id) = pick(&ids, &nr) else {
                    invalid(&mut out)?;
                    continue;
                };
                args(&["winws", "start", id])
            }
            ("dns", nr) => {
                let Some(adapter) = pick(items(&st["adapters"]), nr) else {
                    invalid(&mut out)?;
                    continue;
                };
                let id = adapter["index"].to_string();
                let providers = items(&st["providers"]);
                for (i, p) in providers.iter().enumerate() {
                    writeln!(out, "{}) {}", i + 1, clean(string(&p["name"])))?;
                }
                writeln!(out, "{}", t("0_reset_to_dhcp"))?;
                let nr = ask(&mut input, &mut out, &t("provider_number_enter_to_cancel"))?;
                if nr.is_empty() {
                    continue;
                }
                if nr == "0" {
                    args(&["dns", "reset", &id])
                } else if let Some(p) = pick(providers, &nr) {
                    args(&["dns", "set", &id, string(&p["id"])])
                } else {
                    invalid(&mut out)?;
                    continue;
                }
            }
            ("hosts", "1") => args(&["hosts", if enabled { "off" } else { "on" }]),
            ("tg" | "proxy", "1") => args(&[group, "start"]),
            ("tg" | "proxy" | "winws", "2") => args(&[group, "stop"]),
            ("proxy", "3") => args(&[
                "proxy",
                "mode",
                if st["mode"] == "pac" { "tun" } else { "pac" },
            ]),
            ("tg", "4") => args(&["tg", "advanced", &format!("cfproxy_h2_media={}", !h2)]),
            ("tg", "5") => args(&["tg", "link"]),
            ("tg" | "winws", "3") | ("proxy", "4") => args(&["logs", group, "--tail", "40"]),
            _ => {
                invalid(&mut out)?;
                continue;
            }
        };
        match call(&cmd) {
            Err(e) => writeln!(out, "{}", crate::diagnostics::mask(&ctx.tr(&e.to_string())))?,
            Ok(v) if cmd[0] == "logs" => {
                let lines = names(&v["lines"]);
                if lines.is_empty() {
                    writeln!(out, "{}", t("empty"))?;
                }
                for line in lines {
                    writeln!(out, "{}", clean(&line))?;
                }
            }
            Ok(v) if cmd[1] == "link" => {
                writeln!(out, "{}", clean(v.as_str().unwrap_or(string(&v["link"]))))?
            }
            Ok(_) => writeln!(out, "{}", t("done"))?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn line_menu_maps_one_based_indices_and_survives_eof() {
        let ctx = Context::new(".".into());
        let mut writes = vec![];
        menu(&ctx,&b"x\n1\n1\nfirst\n1\n0\n5\n-1\n1\n1\n1\n0\n0\n4\n1\n"[..],Vec::new(),|cmd|{
            match cmd[0].as_str(){
                "status"=>Ok(Value::Null),
                _ if cmd[1]=="state"=>Ok(json!({"strategies":[{"id":"first"}],"adapters":[{"index":12}],"providers":[{"id":"test"}]})),
                _=>{writes.push(cmd.join(" "));Ok(Value::Null)}
            }
        }).unwrap();
        assert_eq!(
            writes,
            [
                "winws start first",
                "dns set 12 test",
                "dns reset 12",
                "hosts on"
            ]
        );
    }
}
