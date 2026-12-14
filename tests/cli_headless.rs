//! Exercise the actual binary, without a display, controlling terminal or user profile.
use serde_json::Value;
use std::{
    io::{Read, Seek},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::{tempdir, tempfile};

fn cli(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chimera"));
    cmd.current_dir(root)
        .env("CHIMERA_ROOT", root)
        .env("CHIMERA_LANG", "en")
        .env("XDG_CONFIG_HOME", root)
        .env("XDG_CACHE_HOME", root)
        .env("XDG_DATA_HOME", root)
        .stdin(Stdio::null());
    for name in [
        "CHIMERA_DATA",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "WAYLAND_SOCKET",
        "DBUS_SESSION_BUS_ADDRESS",
        "SSH_CONNECTION",
        "SSH_CLIENT",
        "SSH_TTY",
        "SSH_ORIGINAL_COMMAND",
    ] {
        cmd.env_remove(name);
    }
    cmd
}

// File-backed output avoids filling a pipe when large help pages are printed.
fn run(cmd: &mut Command, code: i32) -> (String, String) {
    let mut out = tempfile().unwrap();
    let mut err = tempfile().unwrap();
    let mut child = cmd
        .stdout(out.try_clone().unwrap())
        .stderr(err.try_clone().unwrap())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert_eq!(status.code(), Some(code));
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("headless invocation did not exit");
        }
        thread::sleep(Duration::from_millis(10));
    }
    out.rewind().unwrap();
    err.rewind().unwrap();
    let mut stdout = String::new();
    let mut stderr = String::new();
    out.read_to_string(&mut stdout).unwrap();
    err.read_to_string(&mut stderr).unwrap();
    assert!(!stdout.contains('\x1b') && !stderr.contains('\x1b'));
    (stdout, stderr)
}

fn json(root: &Path, args: &[&str], code: i32) -> Value {
    let (out, err) = run(cli(root).args(args).arg("--json"), code);
    assert!(err.is_empty(), "{err}");
    assert_eq!(out.lines().count(), 1);
    let response: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(response["schema"], 1);
    assert_eq!(response["ok"], code == 0);
    response
}

#[test]
#[cfg(target_os = "linux")]
fn no_display_defaults_to_help_and_no_tray() {
    let dir = tempdir().unwrap();
    let (out, err) = run(&mut cli(dir.path()), 0);
    assert!(out.contains("chimera") && out.contains("tui") && err.is_empty());
    for flag in ["--window", "--tray"] {
        let (out, err) = run(cli(dir.path()).arg(flag), 2);
        assert!(out.is_empty() && err.contains("chimera tui") && err.contains("chimera start"));
    }
    assert!(dir.path().read_dir().unwrap().next().is_none());
}

#[test]
fn ssh_defaults_to_help_even_with_forwarded_display() {
    let dir = tempdir().unwrap();
    for var in [
        "SSH_CONNECTION",
        "SSH_CLIENT",
        "SSH_TTY",
        "SSH_ORIGINAL_COMMAND",
    ] {
        let (out, err) = run(cli(dir.path()).env(var, "ssh").env("DISPLAY", "invalid"), 0);
        assert!(out.contains("chimera") && out.contains("tui") && err.is_empty());
    }
    assert!(dir.path().read_dir().unwrap().next().is_none());
}

#[test]
fn machine_help_is_single_json_document() {
    let dir = tempdir().unwrap();
    for args in [
        vec![],
        vec!["help"],
        vec!["-h"],
        vec!["--help"],
        vec!["help", "lists", "find"],
        vec!["lists", "find", "--help"],
        vec!["--window", "--help"],
    ] {
        let v = json(dir.path(), &args, 0);
        assert_eq!(v["command"], "help");
        assert_eq!(v["level"], "read");
        assert_eq!(v["data"]["lang"], "en");
        let text = v["data"]["help"].as_str().unwrap();
        assert!(text.contains(if args.contains(&"find") {
            "chimera lists find"
        } else {
            "chimera"
        }));
    }
    let ru = json(dir.path(), &["--lang", "ru", "help", "status"], 0);
    assert_eq!(ru["data"]["lang"], "ru");
    assert!(
        ru["data"]["help"]
            .as_str()
            .unwrap()
            .contains("chimera status")
    );
    assert!(dir.path().read_dir().unwrap().next().is_none());
}

#[test]
fn machine_mode_never_blocks_on_a_foreground_process() {
    let dir = tempdir().unwrap();
    for args in [
        vec!["--window"],
        vec!["--window", "--tray"],
        vec!["--tray"],
        vec!["--headless"],
        vec!["tui"],
        vec!["tui", "--simple"],
        vec!["service", "run"],
        vec!["--root"],
    ] {
        assert_eq!(json(dir.path(), &args, 2)["error"]["code"], "usage");
    }
    assert!(dir.path().read_dir().unwrap().next().is_none());
}

#[test]
fn simple_menu_accepts_eof_without_a_terminal() {
    let dir = tempdir().unwrap();
    let (out, err) = run(cli(dir.path()).args(["tui", "--simple"]), 0);
    assert!(out.to_ascii_lowercase().contains("chimera") && err.is_empty());
    assert!(dir.path().read_dir().unwrap().next().is_none());
}

#[test]
fn safe_typo_hints_never_echo_operands_or_execute_commands() {
    let dir = tempdir().unwrap();
    for (args, hint) in [
        (vec!["statsu"], "chimera status"),
        (vec!["list"], "chimera lists"),
        (vec!["lists", "fnd"], "chimera lists find"),
        (vec!["proxy", "lnik"], "chimera proxy link"),
        (vec!["--invalid-flag"], "chimera --help"),
    ] {
        let mut words = args;
        words.push("sensitive-test-value");
        let (out, err) = run(cli(dir.path()).args(&words), 2);
        assert!(
            err.contains(hint) && out.is_empty() && !err.contains("sensitive-test-value"),
            "{err}"
        );
        let v = json(dir.path(), &words, 2);
        assert!(v["error"]["message"].as_str().unwrap().contains(hint));
        assert!(!v.to_string().contains("sensitive-test-value"));
    }
    assert!(dir.path().read_dir().unwrap().next().is_none());
}

#[cfg(unix)]
#[test]
fn invalid_os_argument_is_a_safe_usage_error() {
    use std::os::unix::ffi::OsStrExt;
    let dir = tempdir().unwrap();
    let mut cmd = cli(dir.path());
    cmd.args(["lists", "find"])
        .arg(std::ffi::OsStr::from_bytes(b"fixture-\xff"))
        .arg("--json");
    let (out, err) = run(&mut cmd, 2);
    let response: Value = serde_json::from_str(&out).unwrap();
    assert!(err.is_empty() && !out.contains("fixture"));
    assert_eq!(response["error"]["code"], "usage");
    assert_eq!(response["ok"], false);
}
