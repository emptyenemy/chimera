//! Test the actual Rust executable, always with an isolated portable directory.
//! Only the loopback IPC endpoint is used. No engines, downloads or OS changes.
use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::tempdir;

fn binary(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chimera"));
    cmd.arg("--root")
        .arg(root)
        .env_remove("CHIMERA_DATA")
        .env_remove("CHIMERA_LANG")
        .env_remove("CHIMERA_ROOT")
        .env("XDG_CONFIG_HOME", root)
        .env("XDG_CACHE_HOME", root)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .current_dir(root)
        .stdin(Stdio::null());
    cmd
}

fn call(root: &Path, args: &[&str], code: i32) -> Value {
    let out = binary(root).args(args).arg("--json").output().unwrap();
    let value: Value = serde_json::from_slice(&out.stdout).expect("one JSON document");
    assert_eq!(out.status.code(), Some(code), "{args:?} {}", value["error"]);
    assert_eq!(value["schema"], 1);
    assert_eq!(value["ok"], code == 0);
    value
}

#[test]
fn offline_cli_exit_codes_and_language() {
    let dir = tempdir().unwrap();
    let p = dir.path();
    assert_eq!(
        call(p, &["--version"], 0)["data"]["version"],
        chimera::VERSION
    );
    assert_eq!(
        call(p, &["agent-info", "--lang=en"], 0)["data"]["commands"]
            .as_array()
            .unwrap()
            .len(),
        chimera::catalog().len()
    );
    assert_eq!(
        call(p, &["proxy", "state"], 3)["error"]["code"],
        "not_running"
    );
    assert_eq!(
        call(p, &["lists", "add", "empty"], 2)["error"]["code"],
        "usage"
    );
    assert!(!p.join("data").exists());
    call(p, &["lists", "create", "local"], 0);
    call(
        p,
        &["lists", "add", "local", "test.example", "192.0.2.1/24"],
        0,
    );
    let valid = call(p, &["lists", "validate", "local"], 0);
    assert_eq!(valid["data"]["lists"][0]["networks"], 1);
    fs::write(p.join("lists/local.txt"), "test.example\ninvalid label\n").unwrap();
    let bad = call(p, &["lists", "validate", "local", "--lang", "en"], 1);
    assert_eq!(bad["data"]["lists"][0]["errors"][0]["line"], 2);
    call(p, &["lang", "set", "en"], 0);
    assert_eq!(call(p, &["lang", "show"], 0)["data"]["lang"], "en");
    assert_eq!(
        call(p, &["--lang", "ru", "lang", "show"], 0)["data"]["lang"],
        "ru"
    );
}

struct Owner(Child);
impl Drop for Owner {
    fn drop(&mut self) {
        if let Ok(None) = self.0.try_wait() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

#[test]
fn portable_host_transfers_files_snapshots_and_exits() {
    let tmp = tempdir().unwrap();
    let p = tmp.path();
    call(p, &["config", "set", "update_check", "false"], 0);
    let mut owner = Owner(binary(p).arg("--headless").spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(20);
    while !binary(p)
        .args(["config", "backups", "--json"])
        .output()
        .unwrap()
        .status
        .success()
        || !p.join("data/control.json").is_file()
    {
        assert!(
            Instant::now() < deadline && owner.0.try_wait().unwrap().is_none(),
            "host did not start"
        );
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(call(p, &["start"], 0)["data"]["started"], false);
    let mut save = binary(p)
        .args(["lists", "save", "alpha", "--file", "-", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    save.stdin
        .take()
        .unwrap()
        .write_all("пример.рф\nwww.example.org\n".as_bytes())
        .unwrap();
    assert!(save.wait_with_output().unwrap().status.success());
    assert_eq!(
        call(p, &["lists", "show", "alpha"], 0)["data"]["domains"][0],
        "пример.рф"
    );
    call(p, &["lists", "rename", "alpha", "beta"], 0);
    call(p, &["config", "backup"], 0);
    call(p, &["lang", "set", "en"], 0);
    let list = call(p, &["config", "backups"], 0);
    let latest = &list["data"][0];
    assert_eq!(latest["kind"], "auto");
    let id = latest["id"].as_str().unwrap();
    call(p, &["config", "restore-preview", id], 0);
    call(p, &["config", "restore", id], 1);
    assert_eq!(call(p, &["lang", "show"], 0)["data"]["setting"], "en");
    call(p, &["config", "restore", id, "--confirm"], 0);
    assert_eq!(call(p, &["lang", "show"], 0)["data"]["setting"], "auto");
    call(
        p,
        &[
            "config",
            "export",
            "--sections",
            "lists",
            "--file",
            "shared.json",
        ],
        0,
    );
    assert!(p.join("shared.json").is_file());
    call(p, &["config", "import-preview", "shared.json"], 0);
    call(p, &["stop"], 0);
    assert!(owner.0.wait().unwrap().success());
    assert!(!p.join("data/control.json").exists());
    assert_eq!(
        call(p, &["lists", "show", "beta"], 0)["data"]["domains"][1],
        "www.example.org"
    );
}

#[test]
fn invalid_command_never_echoes_a_secret_argument() {
    let tmp = tempdir().unwrap();
    let data = call(
        tmp.path(),
        &["proxy", "link", "sensitive-test-value", "--bad"],
        2,
    );
    assert!(!data.to_string().contains("sensitive-test-value"));
}

#[test]
#[cfg(feature = "desktop")]
#[ignore = "requires an isolated native desktop session"]
fn native_window_draws_and_quits() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    call(root, &["config", "set", "update_check", "false"], 0);
    call(root, &["config", "set", "close_to_tray", "false"], 0);
    let mut cmd = binary(root);
    for var in ["DISPLAY", "XAUTHORITY", "WAYLAND_DISPLAY"] {
        if let Some(value) = std::env::var_os(var) {
            cmd.env(var, value);
        }
    }
    let mut owner = Owner(cmd.arg("--window").env("HOME", root).spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        assert!(
            Instant::now() < deadline && owner.0.try_wait().unwrap().is_none(),
            "no native frame"
        );
        let out = binary(root).args(["status", "--json"]).output().unwrap();
        if out.status.success() {
            let status: Value = serde_json::from_slice(&out.stdout).unwrap();
            if status["data"]["app"]["window_pids"][0] == owner.0.id() {
                break;
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    call(root, &["stop"], 0);
    assert!(owner.0.wait().unwrap().success());
}
