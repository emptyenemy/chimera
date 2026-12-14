//! Portable Rust updater. The host checks metadata; only an explicit install
//! downloads and verifies a platform-specific binary, then requests normal exit.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(crate) mod bundle;
mod data;
mod files;
mod install;
pub use data::is_data_path;
pub use files::write_manifests;
pub use install::apply_if_requested;

use crate::Context;
use anyhow::{Context as _, Result, bail, ensure};
use parking_lot::Mutex;
use semver::Version;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, LazyLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const MANIFEST: &str = "manifest.txt";
const EXE: &str = if cfg!(windows) {
    "Chimera.exe"
} else {
    "chimera"
};
const REPO: &str = "https://github.com/emptyenemy/chimera";
const RELEASES: &str = "https://api.github.com/repos/emptyenemy/chimera/releases?per_page=30";
const APP_LIMIT: u64 = 256 << 20;
static QUIT: AtomicBool = AtomicBool::new(false);
static OPERATION: Mutex<()> = Mutex::new(());

pub fn quit_requested() -> bool {
    QUIT.load(Ordering::Acquire)
}

pub fn asset_name(version: &str) -> String {
    let suffix = if cfg!(feature = "desktop") {
        ""
    } else {
        "-cli"
    };
    format!(
        "Chimera-{version}-{}-{}{suffix}.zip",
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

fn version(raw: &str) -> Result<Version> {
    Ok(Version::parse(raw.strip_prefix('v').unwrap_or(raw))?)
}
fn dev() -> bool {
    VERSION
        .split_once('-')
        .is_some_and(|(_, pre)| pre.starts_with("dev"))
}

fn packaged(ctx: &Context) -> bool {
    !dev()
        && ctx.root.join(MANIFEST).is_file()
        && std::env::current_exe()
            .and_then(fs::canonicalize)
            .is_ok_and(|exe| {
                ctx.root
                    .join(EXE)
                    .canonicalize()
                    .is_ok_and(|expected| exe == expected)
            })
}

fn digest(bytes: &[u8]) -> String {
    crate::hex(&Sha256::digest(bytes))
}
fn valid_digest(hex: &str) -> bool {
    hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

fn get(url: &str, seconds: u64) -> Result<reqwest::blocking::Response> {
    let client = reqwest::blocking::Client::builder()
        .user_agent(concat!("Chimera/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(seconds))
        .https_only(true)
        .build()?;
    Ok(client.get(url).send()?.error_for_status()?)
}

fn releases() -> Result<Vec<Value>> {
    const LIMIT: u64 = 8 << 20;
    let mut bytes = Vec::new();
    get(RELEASES, 15)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "Release index too large");
    Ok(serde_json::from_slice(&bytes)?)
}

#[derive(Clone)]
struct Asset {
    url: String,
    hash: String,
    size: u64,
}

impl Asset {
    fn find(release: &Value, name: &str) -> Option<Self> {
        let asset = release["assets"]
            .as_array()?
            .iter()
            .find(|a| a["name"] == name)?;
        let tag = release["tag_name"].as_str()?;
        let url = format!("{REPO}/releases/download/{tag}/{name}");
        let url = if asset["browser_download_url"] == url {
            url
        } else {
            String::new()
        };
        let hash = asset["digest"]
            .as_str()
            .and_then(|d| d.strip_prefix("sha256:"))
            .unwrap_or("")
            .to_ascii_lowercase();
        Some(Self {
            url,
            hash,
            size: asset["size"].as_u64().unwrap_or_default(),
        })
    }
    fn verified(&self) -> bool {
        valid_digest(&self.hash) && !self.url.is_empty()
    }
    fn download(&self, limit: u64, mut progress: impl FnMut(f64)) -> Result<Vec<u8>> {
        ensure!(
            self.verified() && self.size <= limit,
            "Unverified or oversized asset"
        );
        let mut response = get(&self.url, 90)?;
        let total = response.content_length().unwrap_or(self.size);
        ensure!(total <= limit, "Asset too large");
        let mut bytes = Vec::new();
        let mut chunk = vec![0; 128 * 1024];
        loop {
            let n = response.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            ensure!(bytes.len() as u64 + n as u64 <= limit, "Asset too large");
            bytes.extend_from_slice(&chunk[..n]);
            if total > 0 {
                progress((bytes.len() as f64 / total as f64).min(1.0));
            }
        }
        Ok(bytes)
    }
}

fn best_release(records: &[Value], beta: bool) -> Option<(Version, &Value, Asset)> {
    records
        .iter()
        .filter_map(|record| {
            let v = version(record["tag_name"].as_str()?).ok()?;
            if record["draft"] == true
                || (!beta && (record["prerelease"] == true || !v.pre.is_empty()))
            {
                return None;
            }
            let name = asset_name(&v.to_string());
            let asset = Asset::find(record, &name).or_else(|| {
                // Only the original 2.0.0 release used the transitional name.
                if v == Version::new(2, 0, 0) {
                    Asset::find(record, &name.replacen("2.0.0-", "2.0.0-rust-", 1))
                } else {
                    None
                }
            })?;
            Some((v, record, asset))
        })
        .max_by(|a, b| a.0.cmp_precedence(&b.0))
}

fn release_notes(dir: &Path, current: &str, lang: &str) -> Value {
    let chosen = if current == "dev" {
        fs::read_dir(dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let name = entry.ok()?.file_name();
                version(name.to_str()?.strip_suffix(".ru.md")?).ok()
            })
            .max()
    } else {
        version(current).ok()
    };
    let Some(v) = chosen else {
        return json!({"version":current,"notes":"","url":null});
    };
    let languages = if lang == "en" {
        &["en", "ru"][..]
    } else {
        &["ru"][..]
    };
    let notes = languages
        .iter()
        .find_map(|lang| fs::read_to_string(dir.join(format!("{v}.{lang}.md"))).ok())
        .unwrap_or_default();
    json!({"version":v.to_string(),"notes":notes.trim(),"url":format!("{REPO}/releases/tag/v{v}")})
}

struct Status {
    info: Value,
    asset: Option<Asset>,
    channel: String,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            info: json!({"current":VERSION,"latest":null,"update":false,"installable":false,"notes":"","url":null,
                "error":null,"checked_at":null,"checking":false,"stage":"idle","progress":0.0}),
            asset: None,
            channel: String::new(),
        }
    }
}

type Shared = Arc<Mutex<Status>>;
static STATUS: LazyLock<Mutex<HashMap<PathBuf, Shared>>> = LazyLock::new(Default::default);

fn snapshot(ctx: &Context, status: &Shared, channel: &str, auto: bool) -> Value {
    let mut info = {
        let state = status.lock();
        if !state.channel.is_empty() && channel != state.channel {
            Status::default().info
        } else {
            state.info.clone()
        }
    };
    info["current_release"] = release_notes(
        &ctx.root.join("release-notes"),
        if dev() { "dev" } else { VERSION },
        &ctx.lang,
    );
    info["channel"] = json!(channel);
    info["auto"] = json!(auto);
    info["frozen"] = json!(packaged(ctx));
    info
}

fn check(ctx: &Context, status: &Shared, channel: &str) -> Result<()> {
    {
        let mut state = status.lock();
        state.channel = channel.to_owned();
        state.info["checking"] = json!(true);
    }
    let records = releases();
    let mut next = Status {
        channel: channel.to_owned(),
        ..Default::default()
    };
    next.info["checked_at"] = json!(jiff::Timestamp::now().as_millisecond() as f64 / 1000.0);
    match records {
        Err(err) => {
            let http = err
                .downcast_ref::<reqwest::Error>()
                .and_then(|err| err.status());
            let message = match http {
                None => ctx.tr("msg.modules.selfupdate.could_not_check_no_network"),
                Some(code) => {
                    let why = if code == reqwest::StatusCode::NOT_FOUND {
                        ctx.tr("msg.modules.selfupdate.releases_are_unavailable_repository_is_private_o")
                    } else {
                        ctx.tr("msg.modules.selfupdate.github_returned")
                            .replace("{p0}", &code.as_u16().to_string())
                    };
                    ctx.tr("msg.modules.selfupdate.could_not_check")
                        .replace("{p0}", &why)
                }
            };
            next.info["error"] = json!(message);
        }
        Ok(items) => {
            if let Some((latest, release, asset)) = best_release(&items, channel == "beta") {
                let update = !dev() && latest.cmp_precedence(&version(VERSION)?).is_gt();
                next.info["latest"] = json!(latest.to_string());
                next.info["update"] = json!(update);
                next.info["installable"] =
                    json!(update && packaged(ctx) && asset.verified() && asset.size <= APP_LIMIT);
                next.info["notes"] = json!(release["body"].as_str().unwrap_or(""));
                next.info["url"] = json!(format!(
                    "{REPO}/releases/tag/{}",
                    release["tag_name"].as_str().unwrap_or("")
                ));
                next.asset = Some(asset);
            }
        }
    }
    *status.lock() = next;
    Ok(())
}

fn install(ctx: &Context, status: &Shared, channel: &str) -> Result<()> {
    ensure!(
        packaged(ctx),
        "{}",
        ctx.tr("msg.ui.updater.running_from_source_update_through_git_not_from")
    );
    let (asset, version) = {
        let mut state = status.lock();
        let needed = ctx.tr("msg.ui.updater.nothing_to_install_check_for_updates_first");
        ensure!(
            state.info["installable"] == true && state.channel == channel,
            "{needed}"
        );
        state.info["stage"] = json!("downloading");
        state.info["progress"] = json!(0.0);
        state.info["error"] = Value::Null;
        (
            state.asset.clone().context(needed)?,
            state.info["latest"]
                .as_str()
                .context("Missing version")?
                .to_owned(),
        )
    };
    let archive = asset.download(APP_LIMIT, |n| status.lock().info["progress"] = json!(n))?;
    ensure!(
        digest(&archive) == asset.hash,
        "{}",
        ctx.tr("err.selfupdate.the_downloaded_archive_s_sha256_does_not_match_t")
    );
    status.lock().info["stage"] = json!("staging");
    install::prepare(ctx, &archive, &asset.hash, &version)?;
    {
        let mut state = status.lock();
        state.info["stage"] = json!("installing");
        state.info["progress"] = json!(1.0);
        state.info["installable"] = json!(false);
    }
    QUIT.store(true, Ordering::Release);
    Ok(())
}

/// Only polls metadata. Download and installation always require a user command.
pub fn background(ctx: &Context) {
    if !packaged(ctx) {
        return;
    }
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(15));
        while !quit_requested() {
            if crate::config::load(&ctx).is_ok_and(|cfg| cfg["update_check"] != false) {
                let _ = run(&ctx, &["update".into(), "check".into()]);
            }
            std::thread::sleep(Duration::from_secs(6 * 3600));
        }
    });
}

pub fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    let [group, action] = args else {
        bail!("update state|check|install, data check|update");
    };
    let _operation = if group == "update" && action == "state" {
        None
    } else {
        ensure!(!quit_requested(), "Update pending");
        Some(OPERATION.try_lock().context("Update already in progress")?)
    };
    if group == "data" {
        ensure!(
            matches!(action.as_str(), "check" | "update"),
            "data check|update"
        );
        return data::run(ctx, action == "update");
    }
    ensure!(group == "update", "update state|check|install");
    let cfg = crate::config::load(ctx)?;
    let channel = cfg["update_channel"].as_str().unwrap_or("stable");
    let status = STATUS.lock().entry(ctx.root.clone()).or_default().clone();
    match action.as_str() {
        "state" => (),
        "check" => check(ctx, &status, channel)?,
        "install" => {
            if let Err(err) = install(ctx, &status, channel) {
                let mut state = status.lock();
                state.info["stage"] = json!("error");
                state.info["error"] = json!(err.to_string());
                return Err(err);
            }
        }
        _ => bail!("update state|check|install"),
    }
    Ok(snapshot(
        ctx,
        &status,
        channel,
        cfg["update_check"] != false,
    ))
}

#[cfg(test)]
mod tests;

/// Check the same archive contract as the native update helper, without installing.
pub fn verify_package(bytes: &[u8], version: &str) -> Result<()> {
    install::package(bytes, version).map(drop)
}

/// Human-friendly output for both the update pane and command line.
pub fn render(ctx: &Context, group: &str, action: &str, data: &Value) -> String {
    let mut lines = Vec::new();
    if group == "update" {
        let ru = ctx.lang == "ru";
        let channel = data["channel"].as_str().unwrap_or("stable");
        lines.push(format!(
            "Chimera {} · {channel}",
            data["current"].as_str().unwrap_or(VERSION)
        ));
        if let Some(err) = data["error"].as_str() {
            lines.push(err.to_owned());
        } else if let Some(v) = data["latest"].as_str() {
            let label = match (ru, data["update"] == true) {
                (true, true) => "Доступна версия",
                (true, false) => "Последняя опубликованная версия",
                (false, true) => "Available version",
                (false, false) => "Latest published version",
            };
            lines.push(format!("{label} {v}"));
            if data["update"] == true
                && let Some(notes) = data["notes"].as_str().filter(|s| !s.trim().is_empty())
            {
                lines.push(notes.trim().to_owned());
            }
        } else if !data["checked_at"].is_null() {
            lines.push(
                if ru {
                    "Для этой сборки пока нет выпусков."
                } else {
                    "No releases for this build yet."
                }
                .to_owned(),
            );
        } else {
            lines.push(
                if ru {
                    "Проверка обновлений ещё не выполнялась."
                } else {
                    "Updates have not been checked yet."
                }
                .to_owned(),
            );
        }
        let stage = data["stage"].as_str().unwrap_or("idle");
        if data["checking"] == true {
            lines.push(
                if ru {
                    "Проверка…"
                } else {
                    "Checking…"
                }
                .to_owned(),
            );
        } else if !matches!(stage, "idle" | "error") {
            let stage = match (ru, stage) {
                (true, "downloading") => "Загрузка",
                (true, "staging") => "Подготовка",
                (true, "installing") => "Установка",
                _ => stage,
            };
            lines.push(format!(
                "{stage} · {:.0}%",
                data["progress"].as_f64().unwrap_or_default() * 100.0
            ));
        }
        return lines.join("\n");
    }
    let installed = action == "update";
    if !installed {
        lines.push(
            ctx.tr("cli.data.current")
                .replace("{version}", data["current"].as_str().unwrap_or("—")),
        );
        if data["update"] != true {
            lines.push(ctx.tr("cli.data.latest"));
            return lines.join("\n");
        }
    }
    let (plan, label, version, fields) = if installed {
        (
            data,
            "cli.data.installed",
            "version",
            ["added", "updated", "kept"],
        )
    } else {
        (
            &data["plan"],
            "cli.data.available",
            "latest",
            ["add", "update", "keep"],
        )
    };
    let mut summary = ctx
        .tr(label)
        .replace("{version}", data[version].as_str().unwrap_or("—"));
    for (field, key) in fields.iter().zip(["{add}", "{update}", "{keep}"]) {
        summary = summary.replace(
            key,
            &plan[*field].as_array().map_or(0, Vec::len).to_string(),
        );
    }
    lines.push(summary);
    for name in plan[fields[2]]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        lines.push(ctx.tr("cli.data.kept").replace("{path}", name));
    }
    if !installed && data["installable"] != true {
        lines.push(
            ctx.tr("cli.data.app_too_old")
                .replace("{version}", data["min_app"].as_str().unwrap_or("?")),
        );
    }
    if data["restarted"] == true {
        lines.push(ctx.tr("cli.data.restarted"));
    }
    if let Some(err) = data["restart_error"].as_str() {
        lines.push(err.to_owned());
    }
    for err in data["apply_errors"].as_array().into_iter().flatten() {
        lines.push(
            ctx.tr("cli.lists.apply_error")
                .replace("{module}", err["module"].as_str().unwrap_or("?"))
                .replace("{error}", err["error"].as_str().unwrap_or("?")),
        );
    }
    lines.join("\n")
}
