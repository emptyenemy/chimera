//! Download and verify external engines. Telegram ships in the Rust executable.
mod archive;
mod sources;
pub use sources::flowseal::regenerate as regenerate_flowseal;
mod transaction;

use crate::{Context, read_json, write_json};
use anyhow::{Context as _, Result, bail, ensure};
use reqwest::blocking::Client;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const META: &str = "component.json";
const MAX_DOWNLOAD: usize = 256 << 20;
const WINDOWS: bool = cfg!(windows);

#[derive(Clone, Copy)]
struct Spec {
    name: &'static str,
    title: &'static str,
    repo: &'static str,
    dir: &'static str,
    pin: &'static str,
    sha256: &'static str,
    windows: &'static [&'static str],
    linux: &'static [&'static str],
}

#[cfg(any(test, target_os = "macos"))]
const MAC_ZAPRET: Spec = Spec {
    name: "winws1",
    title: "ZapretMac (utunws)",
    dir: "zapret1",
    repo: "Flowseal/zapret-mac-discord-youtube",
    pin: "1.1.2",
    sha256: "9895b0ec5d13ec05676f755cde71107e72d2661538440c3cc4f06e0e6d47844f",
    linux: &["utunws"],
    windows: &[],
};
const SPECS: &[Spec] = &[
    #[cfg(not(target_os = "macos"))]
    Spec {
        name: "winws",
        title: "winws2 (zapret2)",
        repo: "bol-van/zapret2",
        dir: "zapret2",
        pin: "v1.0.9",
        sha256: "e0c9bcc6044e285717bab15a2d32f9cb2ea1c266f51bcea03277d6509e47789f",
        windows: &[
            "winws2.exe",
            "WinDivert.dll",
            "WinDivert64.sys",
            "cygwin1.dll",
            "lua/zapret-lib.lua",
            "lua/zapret-antidpi.lua",
        ],
        linux: &["nfqws2", "lua/zapret-lib.lua", "lua/zapret-antidpi.lua"],
    },
    #[cfg(target_os = "macos")]
    MAC_ZAPRET,
    #[cfg(not(target_os = "macos"))]
    Spec {
        name: "winws1",
        title: "winws (zapret1)",
        repo: "bol-van/zapret",
        dir: "zapret1",
        pin: "v72.13",
        sha256: "c493e33a0dc4eba23a8686efdaba55f59755ad6ade3564aebd9d13f4c65e2e0c",
        windows: &[
            "winws.exe",
            "WinDivert.dll",
            "WinDivert64.sys",
            "cygwin1.dll",
        ],
        linux: &["nfqws"],
    },
    Spec {
        name: "singbox",
        title: "sing-box",
        repo: "SagerNet/sing-box",
        dir: "sing-box",
        pin: "v1.14.9",
        sha256: if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            "eabde74438348b7e4566515eb76a7b575578fd38578189ecbd98586e50c462b5"
        } else if cfg!(target_os = "macos") {
            "fd04b6a862e146e63d0669d2f94d390e128023a6a0290f25a16f243457d1a4c6"
        } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            "4b5430e10694163a03abe0781213a4e1d9120394c21b65edcd6337d1b3a0d505"
        } else if WINDOWS {
            "51fe912f6b357aca1863a747e9e521603c922fdc1557eecbef5f1271186c76f1"
        } else {
            "24cadd90f6907ea0c5786a7dd61a3bfc1aa6b6fd0c4455fcf8737b57f6018f33"
        },
        windows: &["sing-box.exe", "libcronet.dll"],
        linux: if cfg!(target_os = "macos") {
            &["sing-box"]
        } else {
            &["sing-box", "libcronet.so"]
        },
    },
    Spec {
        name: "tgproxy",
        title: "TG Proxy (Rust)",
        repo: "emptyenemy/chimera",
        dir: "tg-ws-proxy",
        pin: crate::tg::VERSION,
        sha256: "",
        windows: &[],
        linux: &[],
    },
];

fn spec(ctx: &Context, name: &str) -> Result<Spec> {
    SPECS
        .iter()
        .copied()
        .find(|s| s.name == name)
        .with_context(|| ctx.tr("err.components.unknown").replace("{p0}", name))
}

impl Spec {
    fn builtin(self) -> bool {
        self.name == "tgproxy"
    }
    fn required(self, windows: bool) -> &'static [&'static str] {
        if windows { self.windows } else { self.linux }
    }
    fn root(self, ctx: &Context) -> PathBuf {
        ctx.root.join("bin").join(self.dir)
    }
    fn asset(self, tag: &str) -> String {
        if self.repo == "Flowseal/zapret-mac-discord-youtube" {
            return "ZapretMac-macOS-universal.zip".into();
        }
        match self.name {
            "singbox" => format!(
                "sing-box-{}-{}",
                tag.trim_start_matches('v'),
                if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
                    "darwin-arm64.tar.gz"
                } else if cfg!(target_os = "macos") {
                    "darwin-amd64.tar.gz"
                } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
                    "linux-arm64.tar.gz"
                } else if WINDOWS {
                    "windows-amd64.zip"
                } else {
                    "linux-amd64.tar.gz"
                }
            ),
            _ => format!("{}-{tag}.zip", self.repo.split_once('/').unwrap().1),
        }
    }
    fn error(self, ctx: &Context, code: &str, tag: &str) -> String {
        ctx.tr(&format!("err.components.{code}"))
            .replace("{p0}", self.name)
            .replace("{p1}", tag)
    }
}

pub fn path(ctx: &Context, name: &str) -> Result<PathBuf> {
    Ok(spec(ctx, name)?.root(ctx))
}

pub fn installed(ctx: &Context, name: &str) -> Option<Value> {
    let s = spec(ctx, name).ok()?;
    if s.builtin() {
        return Some(json!({"source":"builtin","version":s.pin}));
    }
    let root = s.root(ctx);
    if !s
        .required(WINDOWS)
        .iter()
        .all(|rel| root.join(rel).is_file())
    {
        return None;
    }
    let meta = read_json(&root.join(META), Value::Null).unwrap_or_default();
    Some(
        json!({"version":meta["version"].as_str(),"source":meta["source"].as_str().unwrap_or("manual")}),
    )
}

fn state(ctx: &Context) -> Value {
    read_json(&ctx.data.join("components.json"), json!({}))
        .ok()
        .filter(Value::is_object)
        .unwrap_or(json!({}))
}

#[derive(Default, Clone)]
struct Progress {
    busy: bool,
    transfer: Option<Value>,
    error: Option<String>,
}
static PROGRESS: LazyLock<Mutex<HashMap<PathBuf, Progress>>> = LazyLock::new(Default::default);

fn progress<T>(root: &Path, f: impl FnOnce(&mut Progress) -> T) -> T {
    let mut map = PROGRESS.lock().unwrap_or_else(|e| e.into_inner());
    f(map.entry(root.to_owned()).or_default())
}

fn key(version: &str) -> Vec<u64> {
    version
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|s| s.parse().ok())
        .collect()
}

fn entry(ctx: &Context, s: Spec, state: &Value) -> Value {
    let inst = installed(ctx, s.name);
    let version = inst.as_ref().and_then(|i| i["version"].as_str());
    let latest = if s.builtin() {
        Some(s.pin)
    } else {
        state["latest"][s.name].as_str()
    };
    let update = version
        .zip(latest)
        .is_some_and(|(current, new)| key(current) < key(new));
    let p = progress(&s.root(ctx), |p| p.clone());
    json!({
        "name":s.name,"title":s.title,"repo":format!("https://github.com/{}",s.repo),
        "present":inst.is_some(),"version":version,"source":inst.as_ref().map(|i|&i["source"]),
        "pinned":s.pin,"latest":latest,"update":update,"busy":p.busy,
        "progress":p.transfer,"error":p.error,"builtin":s.builtin()
    })
}

pub fn status(ctx: &Context) -> Value {
    let state = state(ctx);
    json!({"items":SPECS.iter().map(|s|entry(ctx,*s,&state)).collect::<Vec<_>>(),
           "checked_at":state["checked_at"]})
}

pub fn check_due(ctx: &Context) -> bool {
    jiff::Timestamp::now()
        .as_second()
        .saturating_sub(state(ctx)["checked_at"].as_i64().unwrap_or(0))
        >= 86400
}

/// Background checks never install or upgrade an engine. The explicit check
/// command still lists available versions for missing components.
pub fn maintain(ctx: &Context) -> Result<()> {
    if !check_due(ctx) {
        return Ok(());
    }
    let present: Vec<_> = SPECS
        .iter()
        .copied()
        .filter(|s| !s.builtin() && installed(ctx, s.name).is_some())
        .collect();
    if !present.is_empty() {
        let client = client()?;
        check_with(ctx, &present, |s| github(&client, s, "latest"))?;
    }
    Ok(())
}

pub fn render(ctx: &Context, args: &[String], d: &Value) -> String {
    let ru = ctx.lang == "ru";
    let t = |r: &'static str, e: &'static str| if ru { r } else { e };
    let components = args.first().is_some_and(|s| s == "components");
    let rows = d["items"]
        .as_array()
        .or_else(|| d.as_array())
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(d));
    if rows.is_empty() {
        return t("Нет доступных обновлений.", "No updates available.").into();
    }
    let mut lines = vec![];
    for row in rows {
        let id = row["id"]
            .as_str()
            .or_else(|| row["name"].as_str())
            .unwrap_or("—");
        let title = if components {
            &row["title"]
        } else {
            &row["name"]
        };
        let version = row["version"]
            .as_str()
            .or_else(|| row["current"].as_str())
            .unwrap_or_else(|| {
                if row["present"] == false {
                    t("не установлен", "not installed")
                } else {
                    "—"
                }
            });
        let mut line = format!("{id:<23}  {} · {version}", title.as_str().unwrap_or(id));
        if row["builtin"] == true {
            line.push_str(t(" · встроен", " · built-in"));
        } else if let Some(pin) = row["pinned"].as_str()
            && version != pin
        {
            line.push_str(t(" · проверенная версия ", " · pinned "));
            line.push_str(pin);
        }
        if let Some(latest) = row["latest"].as_str()
            && latest != version
        {
            line.push_str(if row["update"] == true {
                " → "
            } else {
                t(" · последняя ", " · latest ")
            });
            line.push_str(latest);
        }
        if row["restarted"] == true {
            line.push_str(t(" · перезапущен", " · restarted"));
        }
        lines.push(line);
        for key in ["note", "error", "check_error", "restart_error"] {
            if let Some(note) = row[key].as_str().filter(|s| !s.is_empty()) {
                lines.push(format!("  {note}"));
            }
        }
    }
    lines.join("\n")
}

fn client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent("Chimera")
        .https_only(true)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()?)
}

fn github(client: &Client, s: Spec, resource: &str) -> Result<Value> {
    let url = format!(
        "https://api.github.com/repos/{}/releases/{resource}",
        s.repo
    );
    let resp = client.get(url).send()?.error_for_status()?;
    Ok(serde_json::from_reader(resp.take(16 << 20))?)
}

fn valid_tag(tag: &str) -> bool {
    tag.len() <= 100
        && tag.starts_with(|c: char| c.is_ascii_alphanumeric())
        && tag
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-+_".contains(&c))
        && !tag.contains("..")
}

fn tag(ctx: &Context, s: Spec, release: &Value) -> Result<String> {
    release["tag_name"]
        .as_str()
        .filter(|v| valid_tag(v))
        .map(str::to_owned)
        .with_context(|| s.error(ctx, "no_release", ""))
}

pub fn check(ctx: &Context, name: Option<&str>) -> Result<Value> {
    let specs = match name {
        Some(n) => vec![spec(ctx, n)?],
        None => SPECS.to_vec(),
    };
    let client = client()?;
    check_with(ctx, &specs, |s| github(&client, s, "latest"))
}

fn check_with(
    ctx: &Context,
    specs: &[Spec],
    fetch: impl Fn(Spec) -> Result<Value> + Sync,
) -> Result<Value> {
    let mut updates = BTreeMap::new();
    let mut errors = BTreeMap::new();
    // At most three upstreams. A timeout on one mustn't stall the others or
    // prolong shutdown by the sum of all the per-request timeouts.
    let results = std::thread::scope(|scope| {
        let fetch = &fetch;
        let tasks = specs
            .iter()
            .copied()
            .filter(|s| !s.builtin())
            .map(|s| {
                (
                    s,
                    scope.spawn(move || fetch(s).and_then(|v| tag(ctx, s, &v))),
                )
            })
            .collect::<Vec<_>>();
        tasks
            .into_iter()
            .map(|(s, task)| {
                (
                    s,
                    task.join()
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("Check failed"))),
                )
            })
            .collect::<Vec<_>>()
    });
    for (s, result) in results {
        match result {
            Ok(v) => {
                updates.insert(s.name, v);
            }
            Err(e) => {
                errors.insert(s.name, e.to_string());
            }
        }
    }
    if !updates.is_empty() || !errors.is_empty() {
        let _lock = lock(ctx, "components-state", &ctx.data)?;
        let mut state = state(ctx);
        if !state["latest"].is_object() {
            state["latest"] = json!({});
        }
        for (n, v) in updates {
            state["latest"][n] = v.into();
        }
        state["checked_at"] = jiff::Timestamp::now().as_second().into();
        write_json(&ctx.data.join("components.json"), &state)?;
    }
    let mut result = status(ctx);
    for item in result["items"].as_array_mut().unwrap() {
        if let Some(e) = item["name"].as_str().and_then(|n| errors.get(n)) {
            item["check_error"] = json!(e);
        }
    }
    Ok(result)
}

/// Resolve the trusted digest before opening a release archive.
fn resolve(
    ctx: &Context,
    s: Spec,
    version: &str,
    fetch: impl FnOnce(&str) -> Result<Value>,
) -> Result<(String, String)> {
    if version == "pinned" || version == s.pin {
        return Ok((s.pin.to_owned(), s.sha256.to_owned()));
    }
    ensure!(valid_tag(version), "{}", s.error(ctx, "no_release", ""));
    let release = if version == "latest" {
        fetch("latest")?
    } else {
        fetch(&format!("tags/{version}"))?
    };
    let tag = tag(ctx, s, &release)?;
    ensure!(
        version == "latest" || version == tag,
        "{}",
        s.error(ctx, "no_release", "")
    );
    let asset = s.asset(&tag);
    let digest = release["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["name"] == asset)
        .and_then(|a| a["digest"].as_str())
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()))
        .with_context(|| s.error(ctx, "no_digest", &tag))?;
    if tag == s.pin {
        ensure!(
            digest.eq_ignore_ascii_case(s.sha256),
            "{}",
            s.error(ctx, "sha_mismatch", &tag)
        );
    }
    Ok((tag, digest.to_ascii_lowercase()))
}

fn download(client: &Client, s: Spec, root: &Path, tag: &str) -> Result<Vec<u8>> {
    let url = format!(
        "https://github.com/{}/releases/download/{tag}/{}",
        s.repo,
        s.asset(tag)
    );
    let mut response = client
        .get(url)
        .timeout(Duration::from_secs(300))
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(reqwest::Error::without_url)?;
    let total = response.content_length();
    ensure!(
        total.unwrap_or_default() <= MAX_DOWNLOAD as u64,
        "Archive too large"
    );
    let mut data = Vec::new();
    let mut chunk = vec![0; 256 * 1024];
    loop {
        let n = response.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        ensure!(data.len() + n <= MAX_DOWNLOAD, "Archive too large");
        data.extend_from_slice(&chunk[..n]);
        progress(root, |p| {
            p.transfer = Some(json!({"done":data.len(),"total":total}))
        });
    }
    Ok(data)
}

fn lock(ctx: &Context, name: &str, dir: &Path) -> Result<fs::File> {
    fs::create_dir_all(dir)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(format!(".{name}.lock")))?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) if start.elapsed() < Duration::from_secs(600) => {
                std::thread::sleep(Duration::from_millis(200))
            }
            Err(fs::TryLockError::WouldBlock) => {
                bail!("{}", ctx.tr("err.components.busy").replace("{p0}", name))
            }
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

fn install_inner(ctx: &Context, s: Spec, version: &str, only_if_needed: bool) -> Result<bool> {
    if s.builtin() {
        ensure!(
            matches!(version, "latest" | "pinned") || version == s.pin,
            "{}",
            if ctx.lang == "ru" {
                "Ядро Telegram встроено и обновляется вместе с Chimera."
            } else {
                "The Telegram engine ships and updates with Chimera."
            }
        );
        return Ok(false);
    }
    ensure!(
        cfg!(any(
            all(windows, target_arch = "x86_64"),
            all(
                any(target_os = "linux", target_os = "macos"),
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        )),
        "No verified native engine for this platform"
    );
    let root = s.root(ctx);
    transaction::plain_directory(&ctx.root.join("bin"))?;
    ensure!(!root.is_symlink(), "Invalid component directory");
    let _lock = lock(ctx, s.name, &ctx.root.join("bin"))?;
    if only_if_needed
        && let Some(local) = installed(ctx, s.name)
        && local["version"]
            .as_str()
            .is_none_or(|v| key(v) >= key(s.pin))
    {
        return Ok(false);
    }
    progress(&root, |p| {
        *p = Progress {
            busy: true,
            ..Default::default()
        }
    });
    let result: Result<bool> = (|| {
        let client = client()?;
        let (tag, digest) = resolve(ctx, s, version, |r| github(&client, s, r))?;
        let bytes = download(&client, s, &root, &tag)?;
        let files = archive::verify(ctx, s, &tag, &digest, &bytes, WINDOWS)?;
        transaction::install(&root, s, &tag, files)?;
        Ok(true)
    })();
    progress(&root, |p| {
        *p = Progress {
            error: result.as_ref().err().map(ToString::to_string),
            ..Default::default()
        }
    });
    result
}

pub fn install(ctx: &Context, name: &str, version: &str) -> Result<Value> {
    let s = spec(ctx, name)?;
    install_inner(ctx, s, version, false)?;
    Ok(entry(ctx, s, &state(ctx)))
}

pub fn ensure(ctx: &Context, name: &str) -> Result<bool> {
    install_inner(ctx, spec(ctx, name)?, "pinned", true)
}

fn restart(ctx: &Context, s: Spec) -> Result<bool> {
    match s.name {
        "singbox" => crate::proxy::restart_if_running(ctx),
        "winws" | "winws1" if crate::winws::running_engine(ctx)?.as_deref() == Some(s.dir) => {
            crate::winws::restart_if_running(ctx)
        }
        _ => Ok(false),
    }
}

fn install_one(ctx: &Context, s: Spec, version: &str) -> Result<Value> {
    let mut result = install(ctx, s.name, version)?;
    match restart(ctx, s) {
        Ok(restarted) => result["restarted"] = restarted.into(),
        Err(e) => {
            result["restart_error"] = e.to_string().into();
            result["restart_required"] = true.into();
        }
    }
    Ok(result)
}

pub fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    let parts = args.iter().map(String::as_str).collect::<Vec<_>>();
    match parts.as_slice() {
        ["sources", rest @ ..] => sources::run(ctx, rest),
        ["components", "state"] => Ok(status(ctx)),
        ["components", "check"] => check(ctx, None),
        ["components", "check", name] => check(ctx, Some(name)),
        ["components", "install", rest @ ..] => {
            let (name, version) = match rest {
                [name] => (*name, "pinned"),
                [name, "--version", v] => (*name, *v),
                _ => bail!("chimera components install <name|all> [--version <tag>]"),
            };
            if name == "all" {
                return SPECS
                    .iter()
                    .map(|s| install_one(ctx, *s, if s.builtin() { "pinned" } else { version }))
                    .collect::<Result<Vec<_>>>()
                    .map(Value::Array);
            }
            install_one(ctx, spec(ctx, name)?, version)
        }
        ["components", "update"] | ["components", "update", "all"] => {
            let state = check(ctx, None)?;
            let mut updates = vec![];
            for item in state["items"].as_array().unwrap() {
                if item["update"] == true || item["present"] == false {
                    updates.push(install_one(
                        ctx,
                        spec(ctx, item["name"].as_str().unwrap())?,
                        "latest",
                    )?);
                }
            }
            Ok(Value::Array(updates))
        }
        ["components", "update", name] => install_one(ctx, spec(ctx, name)?, "latest"),
        _ => bail!("chimera components <state|check|install|update>"),
    }
}

#[cfg(test)]
mod tests;
