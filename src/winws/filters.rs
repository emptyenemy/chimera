//! Strategy inputs shared by both engine versions.
use super::{Context, hostlists};
use crate::{atomic_write, read_json};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::time::Duration;

pub(super) const PLACEHOLDER: &str = "203.0.113.113/32";
const IPSET_URL: &str = "https://raw.githubusercontent.com/Flowseal/zapret-discord-youtube/refs/heads/main/.service/ipset-service.txt";
const RANGE: &str = "1024-65535";
const SLOTS: [(&str, &str, &str); 2] = [
    ("discord", "ACTIVE_DISCORD_UDP.bin", "Discord UDP"),
    ("game", "ACTIVE_GAME_UDP.bin", "GameFilter UDP"),
];

pub fn validate_game_range(value: &str) -> Result<String> {
    let ports: String = value.chars().filter(|c| !c.is_whitespace()).collect();
    for range in ports.split(',') {
        let port = |s: &str| -> Result<u16> {
            ensure!(
                !s.is_empty()
                    && !s.starts_with('0')
                    && s.len() <= 5
                    && s.bytes().all(|c| c.is_ascii_digit()),
                "Invalid port range. Example: 1024-1934,1936-65535"
            );
            s.parse::<u16>()
                .map_err(|_| anyhow::anyhow!("Port must be in 1..65535"))
        };
        let (start, end) = range.split_once('-').unwrap_or((range, range));
        ensure!(port(start)? <= port(end)?, "Port range start exceeds end");
    }
    Ok(ports)
}

fn game(ctx: &Context) -> Result<(String, String, String)> {
    let config = read_json(&ctx.root.join("config.json"), json!({}))?;
    let range = |key: &str| {
        config[key]
            .as_str()
            .and_then(|s| validate_game_range(s).ok())
            .unwrap_or_else(|| RANGE.into())
    };
    let mode = config["game_filter"]
        .as_str()
        .filter(|s| matches!(*s, "tcp" | "udp" | "all"))
        .unwrap_or("off");
    Ok((
        mode.into(),
        range("game_filter_tcp"),
        range("game_filter_udp"),
    ))
}

pub(super) fn set_game(ctx: &Context, args: &[String]) -> Result<Value> {
    let mut patch = json!({});
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            mode @ ("off" | "all" | "tcp" | "udp") if patch["game_filter"].is_null() => {
                patch["game_filter"] = json!(mode)
            }
            "--tcp" | "--udp" => {
                let key = format!("game_filter_{}", &arg[2..]);
                let value = it
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("Missing range for {arg}"))?;
                let clean = validate_game_range(value).map_err(|_| {
                    anyhow::anyhow!(
                        ctx.tr("err.winws.filters.invalid_port_range_example_1024_1934_1936_65535")
                            .replace("{p0}", value)
                    )
                })?;
                patch[key] = json!(clean);
            }
            _ => bail!(ctx.tr("err.winws.filters.game_filter_mode_off_all_tcp_udp")),
        }
    }
    ensure!(
        !patch["game_filter"].is_null(),
        ctx.tr("err.winws.filters.game_filter_mode_off_all_tcp_udp")
    );
    crate::config::set_values(ctx, &patch)?;
    state(ctx)
}

/// A disabled game protocol drops the entire corresponding profile. Dropping
/// just its port selector would broaden the profile to unrelated traffic.
pub(super) fn apply_game(ctx: &Context, lines: Vec<String>) -> Result<Vec<String>> {
    let (mode, tcp, udp) = game(ctx)?;
    let tcp = matches!(mode.as_str(), "all" | "tcp").then_some(tcp);
    let udp = matches!(mode.as_str(), "all" | "udp").then_some(udp);
    let tcp_wf = tcp.as_ref().map(|s| format!(",{s}")).unwrap_or_default();
    let udp_wf = udp.as_ref().map(|s| format!(",{s}")).unwrap_or_default();
    let mut out = Vec::new();
    for profile in lines.split(|s| s == "--new") {
        if profile.is_empty()
            || profile.iter().any(|a| {
                (tcp.is_none() && a.contains("{GAME_TCP}"))
                    || (udp.is_none() && a.contains("{GAME_UDP}"))
            })
        {
            continue;
        }
        if !out.is_empty() {
            out.push("--new".to_owned());
        }
        out.extend(profile.iter().map(|a| {
            a.replace("{GAME_TCP_WF}", &tcp_wf)
                .replace("{GAME_UDP_WF}", &udp_wf)
                .replace("{GAME_TCP}", tcp.as_deref().unwrap_or_default())
                .replace("{GAME_UDP}", udp.as_deref().unwrap_or_default())
        }));
    }
    Ok(out)
}

fn read_text(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(v) => Ok(v),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e.into()),
    }
}

fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|s| !s.is_empty())
}

fn mode(text: &str) -> &'static str {
    let mut rows = lines(text);
    match (rows.next(), rows.next()) {
        (None, _) => "any",
        (Some(PLACEHOLDER), None) => "none",
        _ => "loaded",
    }
}

fn count(text: &str) -> usize {
    lines(text).filter(|s| *s != PLACEHOLDER).count()
}

pub(super) fn ipset_mode(ctx: &Context) -> Result<&'static str> {
    Ok(mode(&read_text(&hostlists(ctx).join("ipset-all.txt"))?))
}

fn ipset_status(ctx: &Context) -> Result<Value> {
    let root = hostlists(ctx);
    let text = read_text(&root.join("ipset-all.txt"))?;
    let loaded = read_text(&root.join("ipset-all.txt.backup"))?;
    Ok(json!({"state":mode(&text),"count":count(&text),"stored":count(&loaded)}))
}

pub(super) fn set_ipset(ctx: &Context, target: &str) -> Result<Value> {
    let path = hostlists(ctx).join("ipset-all.txt");
    let backup = hostlists(ctx).join("ipset-all.txt.backup");
    let text = read_text(&path)?;
    match target {
        "loaded" => {
            if mode(&text) != "loaded" {
                let saved = read_text(&backup)?;
                ensure!(
                    mode(&saved) == "loaded",
                    ctx.tr("err.winws.filters.no_saved_list_click_update_list_first")
                );
                atomic_write(&path, saved.as_bytes())?;
            }
        }
        "any" | "none" => {
            if mode(&text) == "loaded" {
                atomic_write(&backup, text.as_bytes())?;
            }
            let new = if target == "none" {
                format!("{PLACEHOLDER}\n")
            } else {
                String::new()
            };
            atomic_write(&path, new.as_bytes())?;
        }
        _ => bail!(ctx.tr("err.winws.filters.ipset_state_any_none_loaded")),
    }
    ipset_status(ctx)
}

fn store_download(ctx: &Context, data: &str) -> Result<Value> {
    let mut text = String::new();
    for line in lines(data) {
        let address = line.split('#').next().unwrap_or_default().trim();
        if address.is_empty() {
            continue;
        }
        ensure!(
            address.parse::<ipnet::IpNet>().is_ok() || address.parse::<std::net::IpAddr>().is_ok(),
            "Invalid IP network in downloaded list"
        );
        text.push_str(address);
        text.push('\n');
    }
    ensure!(
        count(&text) > 0,
        ctx.tr("err.winws.filters.the_downloaded_list_is_empty")
    );
    let root = hostlists(ctx);
    let active = ipset_mode(ctx)? == "loaded";
    atomic_write(&root.join("ipset-all.txt.backup"), text.as_bytes())?;
    if active {
        atomic_write(&root.join("ipset-all.txt"), text.as_bytes())?;
    }
    let mut status = ipset_status(ctx)?;
    status["downloaded"] = json!(count(&text));
    Ok(status)
}

pub(super) fn update_ipset(ctx: &Context) -> Result<Value> {
    const MAX: u64 = 32 * 1024 * 1024;
    let response = reqwest::blocking::Client::builder()
        .user_agent("chimera")
        .https_only(true)
        .timeout(Duration::from_secs(20))
        .build()?
        .get(IPSET_URL)
        .send()?
        .error_for_status()?;
    let mut body = String::new();
    response.take(MAX + 1).read_to_string(&mut body)?;
    ensure!(body.len() as u64 <= MAX, "IP list exceeds 32 MiB");
    store_download(ctx, &body)
}

fn candidates(ctx: &Context) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut files = BTreeMap::new();
    let root = ctx.root.join("strategies/assets");
    if root.is_dir() {
        for file in fs::read_dir(root)? {
            let file = file?;
            let path = file.path();
            if !file.file_type()?.is_file() {
                continue;
            }
            if let Some(name) = path
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(|s| s.strip_suffix(".bin"))
                .filter(|s| !s.starts_with("ACTIVE_"))
            {
                files.insert(name.to_string(), fs::read(path)?);
            }
        }
    }
    Ok(files)
}

fn fakes(ctx: &Context) -> Result<Value> {
    let candidates = candidates(ctx)?;
    let mut slots = json!({});
    for (slot, file, label) in SLOTS {
        let path = ctx.root.join("strategies/assets").join(file);
        let active = if path.is_file() {
            Some(fs::read(path)?)
        } else {
            None
        };
        let current = candidates
            .iter()
            .find_map(|(name, data)| (Some(data) == active.as_ref()).then_some(name));
        slots[slot] =
            json!({"label":label,"file":file,"current":current,"present":active.is_some()});
    }
    Ok(json!({"slots":slots,"candidates":candidates.keys().collect::<Vec<_>>()}))
}

pub(super) fn set_fake(ctx: &Context, slot: &str, name: &str) -> Result<Value> {
    let (_, file, _) = SLOTS.iter().find(|(id, _, _)| *id == slot).ok_or_else(|| {
        anyhow::anyhow!(
            ctx.tr("msg.modules.winws.filters.fake_slot_s")
                .replace("%s", "discord / game")
        )
    })?;
    let data = candidates(ctx)?.remove(name).ok_or_else(|| {
        anyhow::anyhow!(
            ctx.tr("msg.modules.winws.filters.no_such_blob_s")
                .replace("%s", name)
        )
    })?;
    atomic_write(&ctx.root.join("strategies/assets").join(file), &data)?;
    fakes(ctx)
}

pub(super) fn state(ctx: &Context) -> Result<Value> {
    let (mode, tcp, udp) = game(ctx)?;
    let status = ipset_status(ctx)?;
    Ok(
        json!({"game":mode,"game_ranges":{"tcp":tcp,"udp":udp},"ipset":status["state"],"ipset_count":status["count"],"ipset_stored":status["stored"],"fakes":fakes(ctx)?}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn port_lists_are_strict() {
        assert_eq!(
            validate_game_range(" 1 , 65534 - 65535 ").unwrap(),
            "1,65534-65535"
        );
        for bad in [
            "", "0", "00", "02", "65536", "1-0", "100-1", "1,", "-1", "+1", "1-", "1--1", "1;2",
            "1.2",
        ] {
            assert!(validate_game_range(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn drops_whole_profiles() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let ctx = Context::new(tmp.path().into());
        crate::write_json(
            &ctx.root.join("config.json"),
            &json!({"game_filter":"tcp","game_filter_tcp":"5000-5100"}),
        )?;
        let input = [
            "--wf-tcp=443{GAME_TCP_WF}",
            "--wf-udp=443{GAME_UDP_WF}",
            "--new",
            "--filter-tcp={GAME_TCP}",
            "--new",
            "--filter-udp={GAME_UDP}",
            "--other",
        ];
        assert_eq!(
            apply_game(&ctx, input.map(String::from).to_vec())?,
            [
                "--wf-tcp=443,5000-5100",
                "--wf-udp=443",
                "--new",
                "--filter-tcp=5000-5100"
            ]
        );
        Ok(())
    }

    #[test]
    fn ipset_update_keeps_mode_and_refuses_bad_downloads() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let ctx = Context::new(tmp.path().into());
        assert!(set_ipset(&ctx, "loaded").is_err());
        assert_eq!(set_ipset(&ctx, "none")?["state"], "none");
        let s = store_download(&ctx, "10.0.0.0/8\r\n192.0.2.1\n")?;
        assert_eq!(
            s,
            json!({"state":"none","count":0,"stored":2,"downloaded":2})
        );
        assert_eq!(set_ipset(&ctx, "loaded")?["count"], 2);
        assert!(store_download(&ctx, "<html>").is_err());
        assert!(store_download(&ctx, "").is_err());
        assert_eq!(ipset_status(&ctx)?["count"], 2);
        assert_eq!(store_download(&ctx, "::1/128")?["count"], 1);
        assert_eq!(set_ipset(&ctx, "any")?["stored"], 1);
        assert_eq!(set_ipset(&ctx, "loaded")?["count"], 1);
        Ok(())
    }

    #[test]
    fn slots_accept_only_candidates_from_assets() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let ctx = Context::new(tmp.path().into());
        let root = ctx.root.join("strategies/assets");
        fs::create_dir_all(&root)?;
        fs::write(root.join("a.bin"), "one")?;
        fs::write(root.join("b.bin"), "two")?;
        assert!(set_fake(&ctx, "game", "../a").is_err());
        assert!(set_fake(&ctx, "discord", "ACTIVE_GAME_UDP").is_err());
        let s = set_fake(&ctx, "game", "b")?;
        assert_eq!(s["slots"]["game"]["current"], "b");
        assert_eq!(s["candidates"], json!(["a", "b"]));
        Ok(())
    }
}
