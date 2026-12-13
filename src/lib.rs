//! Shared application logic. No system or filesystem changes at library load time.
use anyhow::{Context as _, Result};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::LazyLock,
};

mod catalog;
pub use catalog::{Action, Arg, catalog, resolve};
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PROTOCOL: u32 = 1;

#[derive(Clone, Debug)]
pub struct Context {
    pub root: PathBuf,
    pub data: PathBuf,
    pub lang: String,
    pub show_secrets: bool,
}
impl Context {
    pub fn new(root: PathBuf) -> Self {
        static TLS: std::sync::Once = std::sync::Once::new();
        // Keep one TLS provider across reqwest and the embedded Telegram transport.
        #[allow(deprecated)]
        TLS.call_once(|| {
            let _ = tokio_rustls::rustls::crypto::ring::default_provider().install_default();
        });
        Self {
            data: root.join("data"),
            root,
            lang: "ru".into(),
            show_secrets: false,
        }
    }
    pub fn tr(&self, key: &str) -> String {
        match key {
            "cli.cmd.winws.youtube-ws.summary" => {
                return if self.lang == "ru" {
                    "Выбрать режим YouTube WS для профилей Flowseal 2.0."
                } else {
                    "Select the YouTube WS mode for Flowseal 2.0 profiles."
                }
                .into();
            }
            "cli.cmd.winws.youtube-ws.ui" => {
                return if self.lang == "ru" {
                    "Стратегии → YouTube WS"
                } else {
                    "Strategies → YouTube WS"
                }
                .into();
            }
            "cli.cmd.winws.youtube-ws.arg.mode" => {
                return if self.lang == "ru" {
                    "Выбрать режим YouTube WS для профилей Flowseal 2.0."
                } else {
                    "Select the YouTube WS mode for Flowseal 2.0 profiles."
                }
                .into();
            }
            _ => (),
        }
        static RU: LazyLock<Value> = LazyLock::new(|| {
            serde_json::from_str(include_str!("../modules/locales/ru.json")).expect("ru.json")
        });
        static EN: LazyLock<Value> = LazyLock::new(|| {
            serde_json::from_str(include_str!("../modules/locales/en.json")).expect("en.json")
        });
        let lang = if self.lang == "ru" { &RU } else { &EN };
        lang[key]
            .as_str()
            .or_else(|| EN[key].as_str())
            .unwrap_or(key)
            .to_owned()
    }
    pub fn trn(&self, key: &str, n: usize) -> String {
        let category = if self.lang == "ru" {
            match (n % 10, n % 100) {
                (1, 11) | (2..=4, 12..=14) => "many",
                (1, _) => "one",
                (2..=4, _) => "few",
                _ => "many",
            }
        } else if n == 1 {
            "one"
        } else {
            "other"
        };
        let plural = format!("{key}.{category}");
        let s = self.tr(&plural);
        if s == plural { self.tr(key) } else { s }.replace("{count}", &n.to_string())
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    let mut result = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        result.push(DIGITS[usize::from(b >> 4)] as char);
        result.push(DIGITS[usize::from(b & 15)] as char);
    }
    result
}

pub fn mutation_lock() -> &'static parking_lot::ReentrantMutex<()> {
    static LOCK: parking_lot::ReentrantMutex<()> = parking_lot::ReentrantMutex::new(());
    &LOCK
}

pub fn is_admin() -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::geteuid() == 0 }
    }
    #[cfg(windows)]
    {
        unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
    }
}

pub fn read_json(path: &Path, default: Value) -> Result<Value> {
    match fs::read(path) {
        Ok(raw) => serde_json::from_slice(raw.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&raw))
            .with_context(|| format!("Invalid JSON in {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(default),
        Err(e) => Err(e).with_context(|| format!("Read {}", path.display())),
    }
}

pub fn write_json(path: &Path, value: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    atomic_write(path, &bytes)
}

/// Keep the old contents intact even on short writes or full disks.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)
        .map_err(|e| e.error)
        .with_context(|| format!("Replace {}", path.display()))?;
    #[cfg(unix)]
    if let Ok(dir) = fs::File::open(dir) {
        let _ = dir.sync_all();
    }
    Ok(())
}

pub mod check;
pub mod cli;
pub mod components;
pub mod config;
#[cfg(feature = "desktop")]
pub mod desktop;
pub mod diagnostics;
pub mod dns;
pub mod docs;
pub mod fix;
pub mod host;
pub mod hosts;
mod ipc;
#[cfg(feature = "lan")]
mod lan;
pub mod lists;
pub mod providers;
pub mod proxy;
pub mod system;
pub mod tg;
pub mod trial;
pub mod tui;
pub mod update;
pub mod winws;
pub use docs::help;

use anyhow::bail;
use serde_json::json;

impl Context {
    /// Local dispatch, including calls made by the resident owner on behalf of clients.
    pub fn run(&self, args: &[String]) -> Result<Value> {
        let (action, argv) = resolve(args)?;
        if host::remote_desktop() && !cli::local_only(&argv) {
            return ipc::request(self, &argv)?.context("cli.err.not_running");
        }
        let group = action.group.as_str();
        let name = action.name.as_str();
        let execute = || match group {
            "version" => Ok(json!({"version":VERSION,"protocol":PROTOCOL})),
            "docs" | "agent-info" => docs::run(self, &argv),
            "start" | "stop" | "restart" => host::control(self, group),
            "tui" => tui::run(self, &argv),
            "config" | "lang" => config::run(self, &argv),
            "status" | "doctor" | "explain" | "logs" | "panic" => diagnostics::run(self, &argv),
            "service" | "autostart" | "path" | "discord" => system::run(self, &argv),
            "sources" | "components" => components::run(self, &argv),
            "update" | "data" => update::run(self, &argv),
            "lists" => lists::run(self, &argv),
            "winws" => winws::run(self, &argv),
            "tg" => tg::run(self, &argv),
            "proxy" if name == "start" => proxy::explicit_start(self),
            "proxy" => proxy::run(self, &argv),
            "dns" => dns::run(self, &argv),
            "hosts" => hosts::run(self, &argv),
            "providers" => providers::run(self, &argv),
            "check" => check::run(self, &argv),
            "trial" => trial::run(self, &argv),
            "fix" => fix::run(self, &argv),
            _ => bail!("chimera --help"),
        };
        if action.level == "read"
            || (argv.len() == 2
                && matches!(
                    (group, name),
                    ("dns", "probe-config") | ("hosts", "background") | ("tg", "config")
                ))
            || matches!(group, "service" | "start" | "stop" | "restart" | "tui")
        {
            return execute();
        }
        // A running fix can be queried and cancelled. It serializes its individual
        // changes through this same dispatcher.
        let _lock = (!matches!(
            (group, name),
            ("fix", "run" | "cancel" | "revert") | ("panic", _)
        ))
        .then(|| mutation_lock().lock());
        trial::guard(self, &argv)?;
        fix::guard(self, &argv)?;
        let sections: &[&str] = match (group, name) {
            ("hosts" | "dns", "provider-add" | "provider-delete")
            | ("providers", "add" | "edit" | "delete") => &["dns", "hosts"],
            ("hosts", _) => &["hosts"],
            ("dns", "probe-config") => &["config"],
            ("tg", "advanced" | "config" | "regen-secret") => &["telegram"],
            ("winws", "game") => &["config"],
            ("winws", "ipset-update" | "ipset") => &["filters"],
            ("winws", "lists" | "engine" | "autostart" | "start" | "youtube-ws") => &["winws"],
            ("proxy", "start" | "stop" | "core-download") => &[],
            ("proxy", _) => &["proxy"],
            _ => &[],
        };
        let result = if sections.is_empty() {
            execute()
        } else {
            config::automatic(self, sections, &[], execute)
        };
        if (group, name) == ("config", "restore")
            && result.as_ref().is_ok_and(|v| cli::succeeded(action, v))
        {
            trial::abandon(self)?;
            fix::abandon(self)?;
        }
        if let Ok(mut log) = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.data.join("changes.log"))
        {
            let status = if result.as_ref().is_ok_and(|v| cli::succeeded(action, v)) {
                "ok"
            } else {
                "error"
            };
            let _ = writeln!(
                log,
                "{}\tcli\t{}\t{}",
                jiff::ZonedDateTime::now().strftime("%F %T"),
                action.command(),
                status
            );
        }
        result
    }
}
