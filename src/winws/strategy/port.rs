//! Compatibility with the winws1 argument files shipped in strategies/winws1.
//! Only known options are translated. Batch input is parsed as text, never executed.
use anyhow::{Context as _, Result, bail, ensure};
use regex::Regex;
use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

pub(super) const LUA_INIT: [&str; 2] = [
    "--lua-init=@{WINWS}/lua/zapret-lib.lua",
    "--lua-init=@{WINWS}/lua/zapret-antidpi.lua",
];

const KNOWN_FILES: &[(&str, &str)] = &[
    ("quic_initial_www_google_com.bin", "quic_google"),
    ("quic_initial_dbankcloud_ru.bin", "quic_dbank"),
    ("quic_initial_4pda.to.bin", "quic_4pda"),
    ("quic_initial_4pda_to.bin", "quic_4pda"),
    ("tls_clienthello_www_google_com.bin", "tls_google"),
    ("tls_clienthello_max_ru.bin", "tls_max"),
    ("tls_clienthello_4pda_to.bin", "tls_4pda"),
    ("tls_clienthello_sochi_park.bin", "tls_sochi"),
    ("stun.bin", "stun_fake"),
    ("stun2.bin", "stun_fake2"),
    ("ACTIVE_DISCORD_UDP.bin", "udp_discord"),
    ("ACTIVE_GAME_UDP.bin", "udp_game"),
];

const UDP: &[(&str, &str)] = &[
    ("quic", "quic_initial"),
    ("wireguard", "wireguard_initiation"),
    ("dht", "dht"),
    ("discord", "discord_ip_discovery"),
    ("stun", "stun"),
];
const ANY: &str = "known,unknown";
const OTHER_TCP: &str = "~empty,http_req,tls_client_hello";
const OTHER_UDP: &str = "~empty,quic_initial,wireguard_initiation,dht,discord_ip_discovery,stun";
const DEFAULT_TLS: &str = "fake_default_tls";
const DEFAULT_HTTP: &str = "fake_default_http";
const DEFAULT_QUIC: &str = "fake_default_quic";

fn kv(input: &str) -> (&str, &str) {
    input.split_once('=').unwrap_or((input, ""))
}

#[derive(serde::Deserialize)]
struct Flowseal {
    blobs: BTreeMap<String, String>,
    options: Vec<String>,
    profile: Vec<String>,
    modes: BTreeMap<String, Vec<String>>,
}
static FLOW: LazyLock<Flowseal> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../assets/flowseal/profiles.json"))
        .expect("Flowseal manifest")
});

fn yt_profile(mode: &str) -> Result<Vec<String>> {
    let mut profile = FLOW.profile.clone();
    profile.extend(
        FLOW.modes
            .get(mode)
            .context("Unknown YouTube WS mode")?
            .clone(),
    );
    profile.push("--new".into());
    Ok(profile)
}
// The macOS fork uses the first-generation filter and window-size options.
// It does not interpret Lua. Keep the extra profile scoped to the video host.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn mac_youtube_ws(args: &mut Vec<String>, mode: &str) -> Result<()> {
    if mode == "disabled" {
        return Ok(());
    }
    let mut profile = vec![
        "--filter-tcp=443",
        "--hostlist-domains=googlevideo.com",
        "--wssize=1:1",
        "--ip-id=zero",
    ];
    match mode {
        "ws-disorder" => profile.extend([
            "--dpi-desync=multidisorder",
            "--dpi-desync-split-pos=1,midsld-1",
        ]),
        "ws-disorder2" => profile.extend([
            "--dpi-desync=multidisorder",
            "--dpi-desync-split-pos=1,sld+2,midsld+2,endhost-3",
        ]),
        "ws-fake" => profile.extend([
            "--dpi-desync=fake,multidisorder",
            "--dpi-desync-split-pos=1,midsld",
            "--dpi-desync-fake-tls=0x00000000",
            "--dpi-desync-fooling=badseq",
            "--dpi-desync-badseq-increment=-10000",
            "--dpi-desync-badack-increment=-66000",
            "--dpi-desync-repeats=5",
        ]),
        _ => bail!("Unknown YouTube WS mode"),
    }
    let at = args.iter().take_while(|a| a.starts_with("--wf-")).count();
    profile.push("--new");
    args.splice(at..at, profile.into_iter().map(str::to_string));
    Ok(())
}

#[cfg(any(test, not(target_os = "macos")))]
pub(crate) fn youtube_ws(args: &mut Vec<String>, mode: &str) -> Result<()> {
    if mode == "ws-disorder" {
        return Ok(());
    }
    let Some(offset) = args.iter().position(|a| a == "--name=GooglevideoWS") else {
        return Ok(());
    };
    let old = yt_profile("ws-disorder")?;
    if !args[offset..].starts_with(&old) {
        return Ok(());
    }
    let profile = if mode == "disabled" {
        vec![]
    } else {
        yt_profile(mode)?
    };
    args.splice(offset..offset + old.len(), profile);
    if mode == "disabled" {
        if let Some(i) = args
            .windows(FLOW.options.len())
            .position(|v| v == FLOW.options)
        {
            args.drain(i..i + FLOW.options.len());
        }
    } else if mode == "ws-fake" {
        args.insert(0, "--blob=gz:0x00000000".into());
    }
    Ok(())
}
pub(crate) fn native(args: &[String]) -> bool {
    args.iter().any(|a| {
        a.starts_with("--lua-init=")
            || a.starts_with("--lua-desync=")
            || a.starts_with("--wf-tcp-out=")
            || a.starts_with("--wf-udp-out=")
    })
}

fn extract(text: &str) -> Result<String> {
    static CALL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)winws2?\.exe"?\s*(\^\s*$|--)"#).unwrap());
    if !text.to_ascii_lowercase().contains("winws.exe")
        && !text.to_ascii_lowercase().contains("winws2.exe")
    {
        return Ok(text.lines().collect::<Vec<_>>().join(" ").replace('^', ""));
    }
    let mut lines = text.lines();
    let mut line = lines
        .find_map(|s| {
            CALL.captures(s)
                .map(|cap| &s[cap.get(1).unwrap().start()..])
        })
        .context("В тексте нет команды запуска winws.exe с аргументами")?;
    let mut cmd = String::new();
    loop {
        cmd.push_str(line.trim_end());
        if !line.trim_end().ends_with('^') {
            break;
        }
        let Some(next) = lines.next() else {
            break;
        };
        line = next;
        while line.trim().is_empty() {
            let Some(nonempty) = lines.next() else {
                break;
            };
            line = nonempty;
        }
        cmd.push(' ');
    }
    Ok(cmd.replace('^', ""))
}

/// Convert .bat arguments to editable, platform-independent command lines.
pub(crate) fn parse_bat(text: &str) -> Result<Vec<String>> {
    static TOKEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?:[^\s"]|"[^"]*"?)+"#).unwrap());
    let mut args = vec![];
    let command = extract(text)?;
    for token in TOKEN.find_iter(&command) {
        let arg = token.as_str().replace('"', "");
        match arg.as_str() {
            "%YoutubeWSOptions%" => {
                args.extend(FLOW.options.clone());
                continue;
            }
            "%YoutubeWSProfile%" => {
                args.extend(yt_profile("ws-disorder")?);
                continue;
            }
            "--lua-init=@%LUA%blobs.lua" => {
                // Use the reviewed inventory, never run a script supplied with a .bat.
                args.extend(
                    FLOW.blobs
                        .iter()
                        .filter(|(k, _)| command.contains(&format!("={k}")))
                        .map(|(k, v)| format!("--blob={k}:@{{ASSETS}}/{v}")),
                );
                continue;
            }
            "--lua-init=@%LUA%quic-upgrade.lua" => {
                args.push("--lua-init=@{FLOWSEAL}/quic-upgrade.lua".into());
                continue;
            }
            "--lua-init=zero256=string.rep(string.char(0),256)" => {
                args.push(format!("--blob=zero256:0x{}", "00".repeat(256)));
                continue;
            }
            _ => (),
        }
        if arg.is_empty() {
            continue;
        }
        ensure!(
            arg.starts_with("--"),
            "Ожидался аргумент winws, начинающийся с «--»"
        );
        let (key, value) = kv(&arg);
        let value = match (key, value) {
            ("--wf-tcp" | "--wf-tcp-out", v) => v.replace(",%GameFilterTCP%", "{GAME_TCP_WF}"),
            ("--wf-udp" | "--wf-udp-out", v) => v.replace(",%GameFilterUDP%", "{GAME_UDP_WF}"),
            ("--filter-tcp", "%GameFilterTCP%") => "{GAME_TCP}".into(),
            ("--filter-udp", "%GameFilterUDP%") => "{GAME_UDP}".into(),
            (_, v) => v
                .replace("%LUA%", "{WINWS}/lua/")
                .replace("%LISTS%", "{LISTS}/")
                .replace("%BIN%", "{ASSETS}/"),
        };
        ensure!(
            !value.contains('%'),
            "Неизвестная переменная батника: {arg}"
        );
        args.push(if arg.contains('=') {
            format!("{key}={value}")
        } else {
            key.to_owned()
        });
        if key == "--ipset" && value.ends_with("ipset-all.txt") {
            args.push("--ipset={LISTS}/ipset-user.txt".into());
        }
    }
    ensure!(!args.is_empty(), "В стратегии нет аргументов winws");
    Ok(args)
}

fn blob_name(file: &str, asset: bool) -> Result<String> {
    if let Some((_, name)) = KNOWN_FILES.iter().find(|(f, _)| *f == file) {
        return Ok((*name).into());
    }
    let mut stem = file.strip_suffix(".bin").unwrap_or(file).to_owned();
    ensure!(
        !asset || file.ends_with(".bin"),
        "Ожидался .bin-файл: {file}"
    );
    if file.ends_with(".bin") {
        for (prefix, short) in [("tls_clienthello_", "tls_"), ("quic_initial_", "quic_")] {
            if let Some(rest) = stem.strip_prefix(prefix) {
                let mut parts = rest.split('_').collect::<Vec<_>>();
                if parts.len() > 1 && parts[0] == "www" {
                    parts.remove(0);
                }
                if parts.len() > 1
                    && parts.last().is_some_and(|s| {
                        (2..=3).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_lowercase())
                    })
                {
                    parts.pop();
                }
                stem = format!("{short}{}", parts.join("_"));
                break;
            }
        }
    }
    ensure!(
        stem.bytes().any(|c| c.is_ascii_alphanumeric()),
        "Недопустимое имя файла: {file}"
    );
    let mut name = stem.replace(|c: char| !c.is_ascii_alphanumeric(), "_");
    if name.as_bytes()[0].is_ascii_digit() {
        name.insert_str(0, "b_");
    }
    Ok(name)
}

#[derive(Default)]
struct Blobs {
    files: Vec<(String, String)>,
    hex: BTreeMap<String, String>,
}

impl Blobs {
    fn resolve(&mut self, v: &str) -> Result<String> {
        if v == "!" {
            return Ok(DEFAULT_TLS.into());
        }
        if let Some(hex) = v.strip_prefix("0x") {
            ensure!(
                !hex.is_empty() && hex.bytes().all(|c| c.is_ascii_hexdigit()),
                "Недопустимый hex-блоб"
            );
            return Ok(v.into());
        }
        ensure!(
            !v.contains(['@', '+']),
            "Неподдерживаемое значение блоба: {v}"
        );
        let path = v.replace('\\', "/").replacen("%BIN%", "{ASSETS}/", 1);
        ensure!(!path.contains('%'), "Неизвестная переменная батника: {v}");
        let file = path.rsplit('/').next().unwrap_or_default();
        let name = blob_name(file, path.starts_with("{ASSETS}/"))?;
        let reserved = name
            .strip_prefix("zero")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()));
        ensure!(
            !reserved && ![DEFAULT_TLS, DEFAULT_HTTP, DEFAULT_QUIC].contains(&name.as_str()),
            "Имя {name} зарезервировано"
        );
        if let Some((_, existing)) = self.files.iter().find(|(key, _)| key == &name) {
            ensure!(existing == &path, "Имя {name} уже занято файлом {existing}");
        } else {
            self.files.push((name.clone(), path));
        }
        Ok(name)
    }

    fn zero(&mut self, size: usize) -> String {
        let name = format!("zero{size}");
        self.hex
            .entry(name.clone())
            .or_insert_with(|| format!("0x{}", "00".repeat(size)));
        name
    }

    fn declarations(mut self) -> Vec<String> {
        // Keep legacy declaration order, then new assets in first-use order.
        self.files.sort_by_key(|(name, _)| {
            KNOWN_FILES
                .iter()
                .position(|(_, n)| n == name)
                .unwrap_or(usize::MAX)
        });
        self.files
            .into_iter()
            .map(|(name, path)| format!("--blob={name}:@{path}"))
            .chain(self.hex.into_iter().map(|(n, v)| format!("--blob={n}:{v}")))
            .collect()
    }
}

#[derive(Default)]
struct Profile<'a> {
    filters: Vec<String>,
    l7: Vec<&'a str>,
    methods: Vec<&'a str>,
    any: bool,
    tls: Vec<(&'a str, Option<&'a str>)>,
    tls_mod: Option<&'a str>,
    files: HashMap<&'a str, Vec<&'a str>>,
    options: HashMap<&'a str, &'a str>,
}

impl<'a> Profile<'a> {
    fn parse(args: &[&'a str]) -> Result<Self> {
        let mut p = Self::default();
        for arg in args {
            let (key, val) = kv(arg);
            match key {
                "--filter-tcp"
                | "--filter-udp"
                | "--filter-l3"
                | "--filter-l7"
                | "--hostlist"
                | "--hostlist-domains"
                | "--hostlist-exclude"
                | "--hostlist-exclude-domains"
                | "--ipset"
                | "--ipset-ip"
                | "--ipset-exclude"
                | "--ipset-exclude-ip" => {
                    if key == "--filter-l7" && p.l7.is_empty() {
                        p.l7 = val.split(',').collect();
                    }
                    let filter = match (key, val) {
                        ("--filter-tcp", "%GameFilterTCP%") => "--filter-tcp={GAME_TCP}".into(),
                        ("--filter-udp", "%GameFilterUDP%") => "--filter-udp={GAME_UDP}".into(),
                        _ => arg
                            .replace("%LUA%", "{WINWS}/lua/")
                            .replace("%LISTS%", "{LISTS}/"),
                    };
                    ensure!(
                        !filter.contains('%'),
                        "Неизвестная переменная батника: {arg}"
                    );
                    p.filters.push(filter);
                }
                "--ip-id" => {
                    p.options.insert("ip-id", val);
                }
                "--dpi-desync" => {
                    p.methods = val.split(',').collect();
                    for method in &p.methods {
                        ensure!(
                            matches!(
                                *method,
                                "fake"
                                    | "hostfakesplit"
                                    | "syndata"
                                    | "multisplit"
                                    | "multidisorder"
                                    | "fakedsplit"
                                    | "fakeddisorder"
                            ),
                            "Неизвестный метод desync: {method}"
                        );
                    }
                }
                "--dpi-desync-any-protocol" => {
                    p.any = !arg.contains('=') || !matches!(val, "" | "0")
                }
                "--dpi-desync-fake-tls" => p.tls.push((val, p.tls_mod)),
                "--dpi-desync-fake-tls-mod" => {
                    p.tls_mod = Some(val);
                    if let Some(last) = p.tls.last_mut() {
                        last.1 = p.tls_mod;
                    }
                }
                _ => match key.strip_prefix("--dpi-desync-") {
                    Some(
                        k @ ("repeats"
                        | "badseq-increment"
                        | "badack-increment"
                        | "ts-increment"
                        | "split-pos"
                        | "split-seqovl"
                        | "split-seqovl-pattern"
                        | "fakedsplit-pattern"
                        | "hostfakesplit-mod"
                        | "hostfakesplit-midhost"
                        | "cutoff"
                        | "fake-syndata"
                        | "skip-nosni"
                        | "fooling"),
                    ) => {
                        p.options.insert(k, val);
                    }
                    Some(k)
                        if k.strip_prefix("fake-").is_some_and(|n| {
                            matches!(
                                n,
                                "http"
                                    | "unknown"
                                    | "quic"
                                    | "wireguard"
                                    | "dht"
                                    | "discord"
                                    | "stun"
                                    | "unknown-udp"
                            )
                        }) =>
                    {
                        p.files.entry(&k[5..]).or_default().push(val);
                    }
                    _ => bail!("Неизвестная опция winws1: {arg}"),
                },
            }
        }
        Ok(p)
    }

    fn option(&self, key: &str) -> Option<&str> {
        self.options.get(key).copied().filter(|v| !v.is_empty())
    }

    fn allowed(&self, protocol: &str) -> bool {
        self.l7.is_empty() || self.l7.contains(&protocol)
    }

    fn udp(&self) -> Result<bool> {
        let tcp = self.filters.iter().any(|s| s.starts_with("--filter-tcp="));
        let udp = self.filters.iter().any(|s| s.starts_with("--filter-udp="));
        ensure!(
            !(tcp && udp),
            "В профиле нельзя совместить --filter-tcp и --filter-udp"
        );
        if tcp || udp {
            return Ok(udp);
        }
        Ok((!self.l7.is_empty()
            && self
                .l7
                .iter()
                .all(|s| *s == "unknown" || UDP.iter().any(|(k, _)| k == s)))
            || self.files.keys().any(|s| !matches!(*s, "http" | "unknown")))
    }

    fn refs(&self, key: &str, blobs: &mut Blobs) -> Result<Vec<String>> {
        self.files
            .get(key)
            .into_iter()
            .flatten()
            .map(|v| blobs.resolve(v))
            .collect()
    }

    fn modifiers(&self) -> Result<Modifiers> {
        let mut result = Modifiers::default();
        for value in self
            .options
            .get("fooling")
            .into_iter()
            .flat_map(|s| s.split(','))
        {
            match value {
                "ts" => result.fake.push_str(&format!(
                    ":tcp_ts={}",
                    self.option("ts-increment").unwrap_or("-600000")
                )),
                "md5sig" => result.fake.push_str(":tcp_md5"),
                "badseq" => {
                    for (field, key, default) in [
                        ("tcp_seq", "badseq-increment", "-10000"),
                        ("tcp_ack", "badack-increment", "-66000"),
                    ] {
                        let inc = self.option(key).unwrap_or(default);
                        if !matches!(inc, "0" | "0x0") {
                            result.fake.push_str(&format!(":{field}={inc}"));
                        }
                    }
                    result.fake.push_str(":tcp_ts_up");
                }
                "badsum" => result.fake.push_str(":badsum"),
                "datanoack" => result.fake.push_str(":tcp_flags_unset=ACK"),
                "none" => {}
                _ => bail!("Неизвестный fooling: {value}"),
            }
        }
        if let Some(n) = self.option("repeats") {
            result.repeats = format!(":repeats={n}");
        }
        if let Some(mode) = self.options.get("ip-id") {
            ensure!(
                matches!(*mode, "zero" | "rnd" | "seq"),
                "Неизвестный --ip-id={mode}"
            );
            result.ip_id = format!(":ip_id={mode}");
        }
        result.fake.push_str(&result.repeats);
        result.fake.push_str(&result.ip_id);
        Ok(result)
    }

    fn render(self, blobs: &mut Blobs) -> Result<Vec<String>> {
        let mut out = Output::default();
        out.lines.extend(self.filters.iter().cloned());
        let udp = self.udp()?;
        let modifiers = self.modifiers()?;
        if let Some(v) = self.option("cutoff") {
            ensure!(
                v.len() > 1
                    && matches!(v.as_bytes()[0], b'n' | b'd' | b's')
                    && v.as_bytes()[1..].iter().all(u8::is_ascii_digit),
                "Неизвестный --dpi-desync-cutoff={v}"
            );
            out.lines.push(format!("--out-range=<{v}"));
        }
        if !self.methods.is_empty() {
            if udp {
                self.udp_groups(blobs, &modifiers, &mut out)?;
            } else {
                self.tcp_groups(blobs, &modifiers, &mut out)?;
            }
        }
        Ok(out.lines)
    }

    fn udp_groups(&self, blobs: &mut Blobs, m: &Modifiers, out: &mut Output) -> Result<()> {
        ensure!(
            self.methods.iter().all(|s| *s == "fake"),
            "Неподдерживаемый метод UDP: {}",
            self.methods.join(",")
        );
        let mut groups: Vec<(Vec<&str>, Vec<String>)> = vec![];
        for &(name, payload) in UDP {
            let mut ids = self.refs(name, blobs)?;
            if ids.is_empty() {
                if !(self.any && self.allowed(name)) {
                    continue;
                }
                ids.push(if name == "quic" {
                    DEFAULT_QUIC.into()
                } else {
                    blobs.zero(64)
                });
            }
            if let Some((payloads, _)) = groups.iter_mut().find(|(_, existing)| existing == &ids) {
                payloads.push(payload);
            } else {
                groups.push((vec![payload], ids));
            }
        }
        for (payloads, ids) in groups {
            let group = payloads.join(",");
            for id in ids {
                out.fake(&group, &id, "", m, None);
            }
        }
        if self.any {
            let mut ids = self.refs("unknown-udp", blobs)?;
            if ids.is_empty() {
                ids.push(blobs.zero(64));
            }
            for id in ids {
                out.fake(ANY, &id, "", m, Some(OTHER_UDP));
            }
        }
        Ok(())
    }

    fn tcp_groups(&self, blobs: &mut Blobs, m: &Modifiers, out: &mut Output) -> Result<()> {
        let splits: Vec<_> = self
            .methods
            .iter()
            .copied()
            .filter(|s| !matches!(*s, "fake" | "syndata"))
            .collect();
        ensure!(
            splits.len() <= 1,
            "Несовместимые методы: {}",
            self.methods.join(",")
        );
        let http = self.any
            || self.files.contains_key("http")
            || self
                .filters
                .iter()
                .filter_map(|s| s.strip_prefix("--filter-tcp="))
                .next_back()
                .is_some_and(|s| s.split(',').any(|p| p.trim() == "80"));
        if self.methods.contains(&"syndata") {
            let mut line = "syndata".to_owned();
            if let Some(file) = self.option("fake-syndata") {
                line.push_str(&format!(":blob={}", blobs.resolve(file)?));
            }
            line.push_str(&m.repeats);
            out.push("empty", line);
        }
        if self.methods.contains(&"fake") {
            if self.allowed("tls") {
                if self.tls.is_empty() {
                    out.fake(
                        "tls_client_hello",
                        DEFAULT_TLS,
                        &tls_modifier(self.tls_mod.or(Some("rnd,rndsni,dupsid")))?,
                        m,
                        None,
                    );
                }
                for &(file, modifier) in &self.tls {
                    out.fake(
                        "tls_client_hello",
                        &blobs.resolve(file)?,
                        &tls_modifier(modifier)?,
                        m,
                        None,
                    );
                }
            }
            if http && self.allowed("http") {
                let mut ids = self.refs("http", blobs)?;
                if ids.is_empty() {
                    ids.push(DEFAULT_HTTP.into());
                }
                for id in ids {
                    out.fake("http_req", &id, "", m, None);
                }
            }
            if self.any {
                let mut ids = self.refs("unknown", blobs)?;
                if ids.is_empty() {
                    ids.push(blobs.zero(256));
                }
                for id in ids {
                    out.fake(ANY, &id, "", m, Some(OTHER_TCP));
                }
            }
        }
        if let Some(&method) = splits.first() {
            let mut line = if method == "hostfakesplit" {
                self.host_split(m)?
            } else {
                self.split(method, blobs, m)?
            };
            let scope = if self.any {
                line.push_str(&format!(":payload={ANY}"));
                ANY
            } else if http {
                "tls_client_hello,http_req"
            } else {
                "tls_client_hello"
            };
            out.push(scope, line);
        }
        Ok(())
    }

    fn host_split(&self, m: &Modifiers) -> Result<String> {
        let mut line = "hostfakesplit".to_owned();
        let mut host = "";
        let mut order = "0";
        if let Some(options) = self.option("hostfakesplit-mod") {
            for modifier in options.split(',') {
                match kv(modifier) {
                    ("host", value) => host = value,
                    ("altorder", value) => order = value,
                    ("none", _) => {}
                    _ => bail!("Неизвестный hostfakesplit-mod: {modifier}"),
                }
            }
        }
        if !host.is_empty() {
            line.push_str(&format!(":host={host}"));
        }
        if let Some(mid) = self.option("hostfakesplit-midhost") {
            line.push_str(&format!(":midhost={mid}"));
        }
        ensure!(matches!(order, "0" | "1"), "Неизвестный altorder: {order}");
        if order == "1" {
            line.push_str(":nofake2");
        }
        line.push_str(&m.fake);
        Ok(line)
    }

    fn split(&self, method: &str, blobs: &mut Blobs, m: &Modifiers) -> Result<String> {
        let fake = matches!(method, "fakedsplit" | "fakeddisorder");
        let mut line = if method == "multidisorder" {
            "multidisorder_legacy"
        } else {
            method
        }
        .to_owned();
        if let Some(pos) = self.option("split-pos") {
            ensure!(
                !fake || !pos.contains(','),
                "{method} со списком позиций не переводится: {pos}"
            );
            line.push_str(&format!(":pos={pos}"));
        }
        if fake && let Some(file) = self.option("fakedsplit-pattern") {
            line.push_str(&format!(":pattern={}", blobs.resolve(file)?));
        }
        if let Some(seq) = self.option("split-seqovl") {
            line.push_str(&format!(":seqovl={seq}"));
            if let Some(file) = self.option("split-seqovl-pattern") {
                line.push_str(&format!(":seqovl_pattern={}", blobs.resolve(file)?));
            }
        }
        line.push_str(if fake { &m.fake } else { &m.ip_id });
        Ok(line)
    }
}

fn tls_modifier(value: Option<&str>) -> Result<String> {
    let mut list = Vec::new();
    if let Some(value) = value {
        for option in value.split(',').filter(|m| *m != "none") {
            ensure!(
                matches!(option, "rnd" | "rndsni" | "dupsid" | "padencap")
                    || option.starts_with("sni="),
                "Неизвестный tls-mod: {option}"
            );
            list.push(option);
        }
    }
    Ok(list.join(","))
}

#[derive(Default)]
struct Modifiers {
    fake: String,
    repeats: String,
    ip_id: String,
}

#[derive(Default)]
struct Output {
    lines: Vec<String>,
    last: String,
}

impl Output {
    fn push(&mut self, group: &str, action: String) {
        if group != self.last {
            self.last = group.to_owned();
            self.lines.push(format!("--payload={group}"));
        }
        self.lines.push(format!("--lua-desync={action}"));
    }

    fn fake(&mut self, group: &str, id: &str, tls: &str, m: &Modifiers, payload: Option<&str>) {
        let mut line = format!("fake:blob={id}");
        if !tls.is_empty() {
            line.push_str(&format!(":tls_mod={tls}"));
        }
        line.push_str(&m.fake);
        if let Some(p) = payload {
            line.push_str(&format!(":payload={p}"));
        }
        self.push(group, line);
    }
}

pub(crate) fn translate(lines: &[&str]) -> Result<Vec<String>> {
    let mut wf = [None, None];
    let mut profiles = Vec::new();
    let mut blobs = Blobs::default();
    let clean: Vec<_> = lines
        .iter()
        .map(|line| line.trim())
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .collect();
    for (index, segment) in clean.split(|s| *s == "--new").enumerate() {
        let mut args = Vec::new();
        for &arg in segment {
            let (key, value) = kv(arg);
            if matches!(key, "--wf-tcp" | "--wf-udp") {
                ensure!(index == 0, "{key} должна стоять до первого --new");
                ensure!(arg.contains('='), "У опции {key} нет значения");
                ensure!(
                    !value.contains('%'),
                    "Неизвестная переменная батника в {arg}"
                );
                wf[usize::from(key == "--wf-udp")] = Some(format!("{key}-out={value}"));
            } else {
                args.push(arg);
            }
        }
        if !args.is_empty() {
            profiles.push(Profile::parse(&args)?.render(&mut blobs)?);
        }
    }
    let mut result: Vec<_> = wf.into_iter().flatten().collect();
    ensure!(!result.is_empty(), "В стратегии нет --wf-tcp и --wf-udp");
    ensure!(!profiles.is_empty(), "В стратегии нет ни одного профиля");
    result.extend(LUA_INIT.map(str::to_owned));
    result.extend(blobs.declarations());
    for (i, profile) in profiles.into_iter().enumerate() {
        if i != 0 {
            result.push("--new".to_owned());
        }
        result.extend(profile);
    }
    Ok(result)
}

pub(crate) fn profile_label(passthru: &[String]) -> &'static str {
    let text = passthru.join(" ");
    let l7 = passthru
        .iter()
        .find_map(|s| s.strip_prefix("--filter-l7="))
        .unwrap_or_default();
    let ipset = text.contains("--ipset=");
    if l7.contains("discord") {
        "Discord/STUN — голосовой UDP"
    } else if text.contains("{GAME_TCP}") {
        "GAME TCP (включается game-фильтром)"
    } else if text.contains("{GAME_UDP}") {
        "GAME UDP (включается game-фильтром)"
    } else if l7 == "quic" || text.contains("--filter-udp=443") {
        if ipset {
            "QUIC fallback по IP (ipset)"
        } else {
            "QUIC по hostlist"
        }
    } else if text.contains("hostlist-domains=discord.media") {
        "discord.media (TCP)"
    } else if text.contains("list-google.txt") {
        "Google TLS (443)"
    } else if ipset {
        "TCP fallback по IP (ipset)"
    } else if text.contains("--filter-l3=ipv4") {
        "Все TCP-порты (IPv4)"
    } else {
        "Общий HTTP/TLS по hostlist"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_profile_labels_use_filters() {
        for (filters, expected) in [
            (
                "--filter-l7=discord,stun,unknown",
                "Discord/STUN — голосовой UDP",
            ),
            (
                "--filter-l7=quic --ipset={LISTS}/ipset-all.txt",
                "QUIC fallback по IP (ipset)",
            ),
            (
                "--filter-tcp={GAME_TCP}",
                "GAME TCP (включается game-фильтром)",
            ),
            (
                "--filter-tcp=443 --hostlist={LISTS}/list-google.txt",
                "Google TLS (443)",
            ),
        ] {
            let args = filters
                .split_ascii_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            assert_eq!(profile_label(&args), expected);
        }
    }

    #[test]
    fn invalid_inputs_never_drop_unknown_options() {
        for bad in [
            "",
            "taskkill /IM winws.exe",
            "--wf-tcp=%PORTS%",
            "--hostlist=%~dp0file",
            "not-an-option",
        ] {
            assert!(parse_bat(bad).is_err(), "{bad}");
        }
        for bad in [
            "--debug=1",
            "--filter-udp=80",
            "--dpi-desync=unknown",
            "--dpi-desync-fooling=???",
            "--dpi-desync-cutoff=x1",
            "--ip-id=other",
            "--dpi-desync-hostfakesplit-mod=unknown",
        ] {
            assert!(
                translate(&[
                    "--wf-tcp=80",
                    "--filter-tcp=80",
                    "--dpi-desync=hostfakesplit",
                    bad
                ])
                .is_err(),
                "{bad}"
            );
        }
        assert!(translate(&["--wf-tcp=80", "--new", "--wf-tcp=443"]).is_err());
        assert!(translate(&["--wf-tcp=443"]).is_err());
        assert!(translate(&["--filter-tcp=443"]).is_err());
    }

    #[test]
    fn blob_names_and_declarations_are_deterministic() -> Result<()> {
        let mut blobs = Blobs::default();
        for v in [
            "",
            "0xZZ",
            "a+b.bin",
            "@x.bin",
            "C:/dir/",
            "{ASSETS}/",
            "%X%/a.bin",
            "{ASSETS}/foo.dat",
            "C:/fake_default_tls.bin",
            "C:/zero64.bin",
            "C:/.bin",
        ] {
            assert!(blobs.resolve(v).is_err(), "{v}");
        }
        assert_eq!(blobs.resolve("C:/x/9lives.bin")?, "b_9lives");
        assert!(blobs.resolve("D:/x/9lives.bin").is_err());
        assert_eq!(
            blobs.resolve("{ASSETS}/tls_clienthello_www_sferum_ru.bin")?,
            "tls_sferum"
        );
        assert_eq!(
            blobs.resolve("%BIN%stun.bin")?,
            blobs.resolve("{ASSETS}/stun.bin")?
        );
        blobs.zero(4);
        assert_eq!(
            blobs.declarations(),
            [
                "--blob=stun_fake:@{ASSETS}/stun.bin",
                "--blob=b_9lives:@C:/x/9lives.bin",
                "--blob=tls_sferum:@{ASSETS}/tls_clienthello_www_sferum_ru.bin",
                "--blob=zero4:0x00000000"
            ]
        );
        Ok(())
    }

    #[test]
    fn per_file_tls_settings_preserve_order() -> Result<()> {
        let out = translate(&[
            "--wf-tcp=443",
            "--filter-tcp=443",
            "--dpi-desync=fake",
            "--dpi-desync-fake-tls=0xaa",
            "--dpi-desync-fake-tls-mod=rnd",
            "--dpi-desync-fake-tls=0xbb",
            "--dpi-desync-fake-tls-mod=dupsid",
            "--dpi-desync-fake-tls=0xcc",
        ])?;
        assert_eq!(
            &out[out.len() - 3..],
            [
                "--lua-desync=fake:blob=0xaa:tls_mod=rnd",
                "--lua-desync=fake:blob=0xbb:tls_mod=dupsid",
                "--lua-desync=fake:blob=0xcc:tls_mod=dupsid"
            ]
        );
        Ok(())
    }
}

#[cfg(test)]
mod mac_profile_tests {
    #[test]
    fn mac_window_profile_preserves_capture_and_original_profile() {
        let input = vec!["--wf-tcp=443".to_owned(), "--filter-tcp=80".into()];
        for mode in ["ws-disorder", "ws-disorder2", "ws-fake", "disabled"] {
            let mut active = input.clone();
            super::mac_youtube_ws(&mut active, mode).unwrap();
            assert_eq!(active[0], input[0]);
            assert_eq!(active.last(), input.last());
            assert_eq!(active.contains(&"--new".into()), mode != "disabled");
            assert!(!active.iter().any(|a| a.contains("lua")));
        }
    }
}
