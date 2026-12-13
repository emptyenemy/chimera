//! A temporary copy of the running binary performs replacement after the
//! original host exits. No script, privileged service or shell is required.
use super::{
    APP_LIMIT, Context, EXE, MANIFEST, data, digest,
    files::{self, Files, Transaction},
};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::OnceLock;

const FLAG: &str = "--apply-chimera-update";
const HELPER: &str = ".chimera-update-helper-";
// The helper sees EOF only after the parent has released its resources.
static PARENT: OnceLock<ChildStdin> = OnceLock::new();

fn manifest(bytes: &[u8]) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let mut folded = BTreeSet::new();
    for line in std::str::from_utf8(bytes)?
        .lines()
        .filter(|s| !s.is_empty())
    {
        ensure!(
            files::safe_name(line) && line != MANIFEST && folded.insert(line.to_lowercase()),
            "Invalid manifest"
        );
        names.insert(line.to_owned());
    }
    ensure!(
        names.contains(EXE) && names.contains(data::SHIPPED),
        "Missing Rust package files"
    );
    Ok(names)
}

pub(super) fn package(body: &[u8], version: &str) -> Result<Files> {
    let entries = files::unpack(body, APP_LIMIT)?;
    let names = manifest(entries.get(MANIFEST).context("Missing manifest.txt")?)?;
    ensure!(
        names
            .iter()
            .eq(entries.keys().filter(|k| k.as_str() != MANIFEST)),
        "Package manifest mismatch"
    );
    ensure!(
        !names.iter().any(|name| files::reserved(name)),
        "Unexpected package contents"
    );
    let metadata = &entries[data::SHIPPED];
    let build = serde_json::from_slice::<Value>(metadata)?;
    ensure!(
        build["rust_version"] == version && build["rust_asset"] == super::asset_name(version),
        "Not a matching Rust release"
    );
    let shipped = data::Manifest::parse(metadata)?;
    ensure!(
        shipped
            .files
            .keys()
            .eq(entries.keys().filter(|k| data::is_data_path(k))),
        "Data manifest mismatch"
    );
    for (name, hash) in shipped.files {
        ensure!(hash == digest(&entries[&name]), "Data checksum mismatch");
    }
    Ok(entries)
}

fn preserve(rel: &str) -> bool {
    let name = rel.to_ascii_lowercase();
    files::reserved(rel)
        || name.starts_with("lists/")
        || name.ends_with("-user.txt")
        || matches!(
            name.as_str(),
            "strategies/hostlists/ipset-all.txt"
                | "strategies/hostlists/ipset-all.txt.backup"
                | "strategies/assets/active_discord_udp.bin"
                | "strategies/assets/active_game_udp.bin"
        )
}

struct Plan {
    changes: Vec<(String, Option<Vec<u8>>)>,
    transaction: Transaction,
}

impl Plan {
    fn new(root: &Path, mut files: Files) -> Result<Self> {
        let old = manifest(&fs::read(files::target(root, MANIFEST)?)?)?;
        let known = data::Manifest::parse(&fs::read(files::target(root, data::SHIPPED)?)?)?;
        let next = data::Manifest::parse(&files[data::SHIPPED])?;
        let mut tx = Transaction::new(root)?;
        let mut changes = vec![];
        let mut names = old.clone();
        names.extend(files.keys().cloned());
        for name in names {
            let path = files::target(root, &name)?;
            let has = path.try_exists()?;
            let payload = files.remove(&name);
            if has {
                if preserve(&name) {
                    continue;
                }
                ensure!(
                    old.contains(&name) || name == MANIFEST,
                    "Will not overwrite an unmanaged file: {name}"
                );
                if data::is_data_path(&name) {
                    // Ignore manually edited and independently updated strategy files.
                    if payload.is_none()
                        || data::version_key(&known.version) > data::version_key(&next.version)
                        || known.files.get(&name) != Some(&digest(&fs::read(&path)?))
                    {
                        continue;
                    }
                }
            } else if payload.is_none() {
                continue;
            }
            tx.backup(&path)?;
            changes.push((name, payload));
        }
        // Replace the executable and manifest last.
        changes.sort_by_key(|(name, _)| {
            if name == MANIFEST {
                2
            } else {
                u8::from(name == EXE)
            }
        });
        Ok(Self {
            changes,
            transaction: tx,
        })
    }
    fn apply(self, root: &Path, launch: impl FnOnce() -> Result<()>) -> Result<()> {
        self.transaction.commit(|tx| {
            for (name, bytes) in self.changes {
                let target = files::target(root, &name)?;
                tx.change(&target, bytes.as_deref(), name == EXE)?;
            }
            launch()
        })
    }
}

fn mode() -> &'static str {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.windows(2).any(|p| p[0] == "service" && p[1] == "run") {
        "service"
    } else if !cfg!(feature = "desktop") || args.iter().any(|a| a == "--headless") {
        "headless"
    } else {
        "window"
    }
}

fn helper_command(helper: &Path) -> Command {
    #[cfg(target_os = "linux")]
    if mode() == "service" && std::env::var_os("INVOCATION_ID").is_some() {
        // systemd terminates other members of the old service cgroup when its
        // main process exits. Give the helper its own transient user unit.
        // --pipe passes our handshake descriptors. We never wait for the unit.
        let mut cmd = Command::new("systemd-run");
        cmd.args([
            "--user",
            "--quiet",
            "--collect",
            "--pipe",
            "--service-type=exec",
            "--expand-environment=no",
        ]);
        if std::env::var_os("CHIMERA_DATA").is_some() {
            cmd.arg("--setenv=CHIMERA_DATA");
        }
        cmd.arg("--").arg(helper);
        return cmd;
    }
    Command::new(helper)
}

pub(super) fn prepare(ctx: &Context, archive: &[u8], hash: &str, version: &str) -> Result<()> {
    let tmp = tempfile::Builder::new()
        .prefix(HELPER)
        .tempdir_in(&ctx.root)?;
    let helper = tmp.path().join(EXE);
    fs::copy(std::env::current_exe()?, &helper)?;
    let mut cmd = helper_command(&helper);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .args([FLAG, hash, version, mode()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().context("No update pipe")?;
    let send = (|| -> Result<()> {
        input.write_all(&(archive.len() as u64).to_le_bytes())?;
        input.write_all(archive)?;
        let mut reader =
            std::io::BufReader::new(child.stdout.take().context("No update response")?);
        let mut answer = String::new();
        reader.read_line(&mut answer)?;
        ensure!(
            answer.trim() == "READY",
            "Update preparation failed: {}",
            answer.trim()
        );
        input.write_all(b"Y")?;
        Ok(())
    })();
    if let Err(err) = send {
        drop(input);
        let _ = child.wait();
        return Err(err);
    }
    // The host will now request graceful shutdown, including managed children.
    PARENT
        .set(input)
        .map_err(|_| anyhow::anyhow!("Another update pending"))?;
    let _ = tmp.keep();
    // A long-running parent must not wait here: the helper waits for our exit.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn helper_root(exe: &Path) -> Result<PathBuf> {
    ensure!(
        exe.file_name().is_some_and(|s| s == EXE),
        "Invalid update helper"
    );
    let dir = exe.parent().context("Missing updater directory")?;
    ensure!(
        dir.file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with(HELPER)),
        "Not an update helper"
    );
    let root = dir.parent().context("Missing installation")?;
    ensure!(
        files::file_digest(exe)? == files::file_digest(&files::target(root, EXE)?)?,
        "Update helper version mismatch"
    );
    Ok(root.to_owned())
}

// Windows keeps mapped images locked until process exit. Pass the single
// temporary helper name to its successor, which can remove it afterwards.
#[cfg(windows)]
fn clean_previous_helper() -> Result<()> {
    let Some(name) = std::env::var("CHIMERA_OLD_UPDATER").ok() else {
        return Ok(());
    };
    let Some(hash) = std::env::var("CHIMERA_OLD_UPDATER_SHA256").ok() else {
        return Ok(());
    };
    ensure!(
        name.strip_prefix(HELPER)
            .is_some_and(|id| id.len() == 6 && id.bytes().all(|c| c.is_ascii_alphanumeric())),
        "Not an updater directory"
    );
    let exe = std::env::current_exe()?;
    let root = exe.parent().context("Missing app folder")?;
    let file = files::target(root, &format!("{name}/{EXE}"))?;
    ensure!(
        files::file_digest(&file)? == hash,
        "Unexpected helper contents"
    );
    for _ in 0..20 {
        if fs::remove_file(&file).is_ok() {
            let _ = fs::remove_dir(root.join(name));
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Ok(())
}

fn relaunch(root: &Path, mode: &str) -> Result<()> {
    let mut cmd = Command::new(root.join(EXE));
    #[cfg(windows)]
    {
        let exe = std::env::current_exe()?;
        let name = exe
            .parent()
            .and_then(Path::file_name)
            .context("Missing helper folder")?;
        cmd.env("CHIMERA_OLD_UPDATER", name)
            .env("CHIMERA_OLD_UPDATER_SHA256", files::file_digest(&exe)?);
    }
    match mode {
        "service" => cmd.args(["service", "start"]),
        "headless" => cmd.arg("--headless"),
        "window" => cmd.arg("--window"),
        _ => bail!("Unknown relaunch mode"),
    };
    cmd.current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

fn apply(root: &Path, hash: &str, version: &str, mode: &str) -> Result<()> {
    ensure!(
        super::version(version)?
            .cmp_precedence(&super::version(super::VERSION)?)
            .is_gt(),
        "Not a newer release"
    );
    let mut input = std::io::stdin().lock();
    let mut len = [0; 8];
    input.read_exact(&mut len)?;
    let len = u64::from_le_bytes(len);
    ensure!(len <= APP_LIMIT, "Archive too large");
    let mut body = vec![0; len as usize];
    input.read_exact(&mut body)?;
    ensure!(digest(&body) == hash, "Invalid package digest");
    let plan = Plan::new(root, package(&body, version)?)?;
    drop(body);
    writeln!(std::io::stdout(), "READY")?;
    std::io::stdout().flush()?;
    let mut confirm = [0];
    input.read_exact(&mut confirm)?;
    ensure!(
        confirm == *b"Y" && input.read(&mut confirm)? == 0,
        "Installation cancelled"
    );
    #[cfg(windows)]
    std::thread::sleep(std::time::Duration::from_millis(500));
    // If even starting the new executable fails, restore the previous files
    // and relaunch the old version. Report the original error in update.log.
    plan.apply(root, || relaunch(root, mode)).inspect_err(|_| {
        let _ = relaunch(root, mode);
    })
}

/// Call before normal CLI dispatch. Never accept an externally supplied install directory.
pub fn apply_if_requested() -> Result<bool> {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_none_or(|a| a != FLAG) {
        #[cfg(windows)]
        let _ = clean_previous_helper();
        return Ok(false);
    }
    let args: Vec<_> = args.map(|s| s.to_string_lossy().into_owned()).collect();
    let [hash, version, mode] = args.as_slice() else {
        bail!("Invalid update request")
    };
    let exe = std::env::current_exe()?;
    let root = helper_root(&exe)?;
    let result = apply(&root, hash, version, mode);
    if let Err(err) = &result {
        let _ = writeln!(std::io::stdout(), "ERROR {err}");
    }
    let log_dir = std::env::var_os("CHIMERA_DATA")
        .map_or_else(|| root.join("data"), PathBuf::from)
        .join("logs");
    if fs::create_dir_all(&log_dir).is_ok()
        && let Ok(mut log) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_dir.join("update.log"))
    {
        let _ = writeln!(log, "{} {version} {result:?}", jiff::Timestamp::now());
    }
    if fs::remove_file(&exe).is_ok()
        && let Some(dir) = exe.parent()
    {
        let _ = fs::remove_dir(dir);
    }
    result.map(|_| true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::{VERSION, tests::zip, write_manifests};

    fn bundle(path: &Path, entries: &[(&str, &[u8])]) -> Vec<u8> {
        for (name, bytes) in entries {
            crate::atomic_write(&path.join(name), bytes).unwrap();
        }
        write_manifests(path, "2026.12.10").unwrap();
        let manifest = fs::read(path.join(MANIFEST)).unwrap();
        let data = fs::read(path.join(data::SHIPPED)).unwrap();
        let mut all = entries.to_vec();
        all.push((MANIFEST, &manifest));
        all.push((data::SHIPPED, &data));
        zip(&all)
    }

    #[test]
    fn only_owned_files_change_and_user_slots_survive() {
        let current = tempfile::tempdir().unwrap();
        let new = tempfile::tempdir().unwrap();
        let root = current.path();
        let slot = "strategies/assets/ACTIVE_DISCORD_UDP.bin";
        bundle(
            root,
            &[
                (EXE, b"old"),
                ("obsolete", b"x"),
                ("lists/a.txt", b"mine"),
                (slot, b"user"),
                ("strategies/custom.txt", b"initial"),
            ],
        );
        fs::write(root.join("strategies/custom.txt"), b"edited").unwrap();
        fs::write(root.join("config.json"), b"mine").unwrap();
        let next = bundle(
            new.path(),
            &[
                (EXE, b"new"),
                ("lists/a.txt", b"updated"),
                ("lists/b.txt", b"new list"),
                (slot, b"default"),
                ("strategies/custom.txt", b"update"),
            ],
        );
        assert!(package(&next, "0.0.0").is_err());
        let files = package(&next, VERSION).unwrap();
        let plan = Plan::new(root, files).unwrap();
        assert_eq!(fs::read(root.join(EXE)).unwrap(), b"old");
        plan.apply(root, || Ok(())).unwrap();
        assert_eq!(fs::read(root.join(EXE)).unwrap(), b"new");
        assert_eq!(fs::read(root.join("lists/a.txt")).unwrap(), b"mine");
        assert_eq!(fs::read(root.join("lists/b.txt")).unwrap(), b"new list");
        assert_eq!(
            fs::read(root.join("strategies/custom.txt")).unwrap(),
            b"edited"
        );
        assert_eq!(fs::read(root.join(slot)).unwrap(), b"user");
        assert_eq!(fs::read(root.join("config.json")).unwrap(), b"mine");
        assert!(!root.join("obsolete").exists());
    }

    #[test]
    fn failed_relaunch_restores_previous_binary_and_manifest() {
        let current = tempfile::tempdir().unwrap();
        let new = tempfile::tempdir().unwrap();
        let root = current.path();
        bundle(root, &[(EXE, b"old"), ("stale", b"old file")]);
        let manifest = fs::read(root.join(MANIFEST)).unwrap();
        let next = bundle(new.path(), &[(EXE, b"new"), ("added", b"new file")]);
        let plan = Plan::new(root, package(&next, VERSION).unwrap()).unwrap();
        assert!(plan.apply(root, || bail!("Cannot launch")).is_err());
        assert_eq!(fs::read(root.join(EXE)).unwrap(), b"old");
        assert_eq!(fs::read(root.join("stale")).unwrap(), b"old file");
        assert_eq!(fs::read(root.join(MANIFEST)).unwrap(), manifest);
        assert!(!root.join("added").exists());
    }

    #[test]
    fn package_rejects_missing_manifest_and_non_native_assets() {
        assert!(package(&zip(&[(EXE, b"old")]), VERSION).is_err());
        assert!(
            package(
                &zip(&[("main.py", b"x"), (MANIFEST, b"main.py\n")]),
                VERSION
            )
            .is_err()
        );
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("config.json"), b"private").unwrap();
        assert!(write_manifests(dir.path(), "2026.01.12").is_err());
    }
}
