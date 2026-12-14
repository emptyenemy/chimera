//! Standard input on a one-shot SSH command may already be at EOF.
use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn cli(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chimera"));
    cmd.current_dir(root)
        .arg("--root")
        .arg(root)
        .args(["--lang", "en"])
        .env_remove("CHIMERA_DATA")
        .env_remove("CHIMERA_ROOT")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root)
        .env("XDG_CACHE_HOME", root)
        .env("XDG_DATA_HOME", root)
        .stdin(Stdio::null());
    cmd
}

fn save(root: &Path, args: &[&str], input: Option<&[u8]>, expected_exit: i32) -> Value {
    let mut cmd = cli(root);
    cmd.args(["lists", "save", "sample", "--json"])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if input.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd.spawn().unwrap();
    if let Some(bytes) = input {
        child.stdin.take().unwrap().write_all(bytes).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    let value: Value = serde_json::from_slice(&out.stdout).expect("one JSON document");
    assert_eq!(out.status.code(), Some(expected_exit), "{value}");
    assert_eq!(value["ok"], expected_exit == 0);
    value
}

struct Owner(Child);

impl Drop for Owner {
    fn drop(&mut self) {
        if self.0.try_wait().unwrap().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

fn check(root: &Path) {
    let path = root.join("lists/sample.txt");
    let initial = b"safe.example\n";
    save(root, &[], Some(initial), 0);
    for stdin in [None, Some(&b"  \t\r\n"[..])] {
        let v = save(root, &[], stdin, 1);
        assert!(v["error"]["message"].as_str().unwrap().contains("--file -"));
        assert_eq!(fs::read(&path).unwrap(), initial);
    }

    // Trailing newlines would fit after normalization. The raw input must
    // already be bounded before it is buffered, sent over IPC or normalized.
    let mut oversized = initial.to_vec();
    oversized.resize((2 << 20) + 1, b'\n');
    fs::write(root.join("large.txt"), &oversized).unwrap();
    for (args, stdin) in [
        (&[][..], Some(oversized.as_slice())),
        (&["--file", "large.txt"][..], None),
    ] {
        let v = save(root, args, stdin, 1);
        assert!(v["error"]["message"].as_str().unwrap().contains("2 MiB"));
        assert_eq!(fs::read(&path).unwrap(), initial);
    }
    save(root, &[], Some(&oversized[..2 << 20]), 0);
    assert_eq!(fs::read(&path).unwrap(), initial);
    save(root, &["--file", "-"], None, 0);
    assert_eq!(fs::read(&path).unwrap(), b"\n");
    save(root, &[], Some(initial), 0);
    fs::write(root.join("empty.txt"), b"").unwrap();
    save(root, &["--file=empty.txt"], None, 0);
    assert_eq!(fs::read(&path).unwrap(), b"\n");
}

#[test]
fn list_save_rejects_implicit_eof_and_oversize_offline() {
    let tmp = tempfile::tempdir().unwrap();
    check(tmp.path());
}

#[test]
fn list_save_rejects_implicit_eof_and_oversize_with_owner() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    assert!(
        cli(root)
            .args(["config", "set", "update_check", "false"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let mut owner = Owner(cli(root).arg("--headless").spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(20);
    while !root.join("data/control.json").is_file()
        || !cli(root).arg("status").output().unwrap().status.success()
    {
        assert!(Instant::now() < deadline && owner.0.try_wait().unwrap().is_none());
        thread::sleep(Duration::from_millis(50));
    }
    check(root);
    assert!(cli(root).arg("stop").output().unwrap().status.success());
    assert!(owner.0.wait().unwrap().success());
}
