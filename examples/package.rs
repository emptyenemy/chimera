//! cargo run --locked --release --example package [--no-default-features]
//!
//! Builds a matching executable and a portable archive in target/dist/. Runtime
//! data (even tracked lists edited by a running app) must never be copied from
//! the working directory. Use one immutable Git tree for the shipped defaults.
use anyhow::{Context, Result, ensure};
use chimera::update;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zip::write::SimpleFileOptions;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const EXE: &str = if cfg!(windows) {
    "Chimera.exe"
} else {
    "chimera"
};
const CATALOG_LICENSE: &str = "licenses/v2fly.txt";
const TG_LICENSE: &str = "licenses/tg-ws-proxy.txt";
const INPUTS: &[&str] = &[
    "LICENSE",
    "AGENTS.md",
    "skills/chimera/SKILL.md",
    "skills/chimera/CHANGELOG.md",
    "modules/dns_providers.json",
    "themes/catalog.json",
    "themes/README.md",
    "themes/licenses",
    "lists",
    "strategies",
    "release-notes",
];

fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .context("Packaging requires a Git checkout")?;
    ensure!(
        output.status.success(),
        "git {}: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

fn git_text(root: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git(root, args)?)?.trim().to_owned())
}

// A portable archive may be assembled before local gitlinks have been committed.
fn versions() -> Result<BTreeMap<String, String>> {
    Ok(serde_json::from_str(include_str!(
        "../assets/flowseal/versions.json"
    ))?)
}
const FLOWSEAL_FILES: &[(&str, &[u8])] = &[
    (
        "assets/flowseal/LICENSE.txt",
        include_bytes!("../assets/flowseal/LICENSE.txt"),
    ),
    (
        "assets/flowseal/profiles.json",
        include_bytes!("../assets/flowseal/profiles.json"),
    ),
    (
        "assets/flowseal/quic-upgrade.lua",
        include_bytes!("../assets/flowseal/quic-upgrade.lua"),
    ),
    (
        "assets/flowseal/wssize-compensate.lua",
        include_bytes!("../assets/flowseal/wssize-compensate.lua"),
    ),
    (
        "assets/flowseal/wssize-retry.lua",
        include_bytes!("../assets/flowseal/wssize-retry.lua"),
    ),
];
fn resource(name: &str) -> bool {
    if name.eq_ignore_ascii_case("strategies/default.txt") {
        return false;
    }
    if FLOWSEAL_FILES.iter().any(|(path, _)| *path == name) {
        return true;
    }
    if !name.split('/').all(|part| {
        !part.is_empty()
            && !part.starts_with('.')
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    }) {
        return false;
    }
    if cfg!(target_os = "macos") && name.starts_with("assets/zapret-mac/") && name.ends_with(".txt")
    {
        return true;
    }
    match name.rsplit_once('/') {
        Some(("themes/licenses", file)) => file.ends_with(".txt"),
        Some(("release-notes", file)) => [".ru.md", ".en.md"].iter().any(|suffix| {
            file.strip_suffix(suffix)
                .is_some_and(|v| semver::Version::parse(v).is_ok())
        }),
        // These four templates are initialized on first install and kept
        // during upgrades. They do not participate in data-only updates.
        _ => {
            INPUTS.contains(&name)
                || update::is_data_path(name)
                || matches!(
                    name,
                    "assets/logo/chimera.ico"
                        | "assets/logo/chimera.svg"
                        | "strategies/hostlists/list-exclude-user.txt"
                        | "strategies/hostlists/ipset-exclude-user.txt"
                        | "strategies/assets/ACTIVE_DISCORD_UDP.bin"
                        | "strategies/assets/ACTIVE_GAME_UDP.bin"
                )
        }
    }
}

fn stage(root: &Path, dest: &Path, exe: &Path) -> Result<()> {
    let commit = git_text(root, &["rev-parse", "--verify", "HEAD"])?;
    let date = git_text(
        root,
        &[
            "log",
            "-1",
            "--format=%cd",
            "--date=format:%Y.%m.%d",
            &commit,
        ],
    )?;
    eprintln!("Using shipped data from {commit} ({date})");
    let mut args = vec![
        "-c",
        "core.autocrlf=false",
        "-c",
        "core.eol=lf",
        "archive",
        "--format=tar",
        &commit,
        "--",
    ];
    args.extend_from_slice(INPUTS);
    let bytes = git(root, &args)?;
    let mut paths = BTreeSet::new();
    for entry in tar::Archive::new(bytes.as_slice()).entries()? {
        let mut entry = entry?;
        if entry.header().entry_type().is_dir() {
            continue;
        }
        let name = String::from_utf8(entry.path_bytes().into_owned())?;
        if !resource(&name) {
            continue;
        }
        ensure!(
            entry.header().entry_type().is_file() && paths.insert(name.to_ascii_lowercase()),
            "Unexpected or duplicate entry {name}"
        );
        let target = dest.join(name);
        fs::create_dir_all(target.parent().unwrap())?;
        io::copy(&mut entry, &mut File::create_new(target)?)?;
    }
    for required in [
        "LICENSE",
        "themes/catalog.json",
        "lists/youtube.txt",
        "strategies/general.txt",
        "modules/dns_providers.json",
        "skills/chimera/SKILL.md",
    ] {
        ensure!(
            dest.join(required).is_file(),
            "Missing required file {required}"
        );
    }
    fs::create_dir_all(dest.join("assets/flowseal"))?;
    for (name, data) in FLOWSEAL_FILES {
        fs::write(dest.join(name), data)?;
    }
    // Worktrees may contain private edits. Only use the exact clean upstream
    // release, or the pre-generated files shipped in a Git archive.
    let flow = root.join("upstream/zapret-discord-youtube");
    if flow.join(".git").exists() {
        ensure!(
            git_text(&flow, &["rev-parse", "HEAD"])? == "7c8937de28e0cf6534e565f2ee3820450018e7f0"
                && git_text(&flow, &["status", "--porcelain", "--untracked-files=all"])?.is_empty(),
            "Use a clean checkout of Flowseal 2.0.0 to regenerate packaged data"
        );
        chimera::components::regenerate_flowseal(&flow, &dest.join("strategies"))?;
    }
    ensure!(
        dest.join("strategies/alt14.txt").exists(),
        "Missing Flowseal 2.0 profiles"
    );
    #[cfg(target_os = "macos")]
    {
        fs::create_dir_all(dest.join("assets/zapret-mac"))?;
        for file in fs::read_dir(root.join("assets/zapret-mac"))? {
            let file = file?;
            let src = file.path();
            ensure!(
                file.file_type()?.is_file() && src.extension().is_some_and(|ext| ext == "txt"),
                "Invalid macOS profile"
            );
            fs::copy(&src, dest.join("assets/zapret-mac").join(file.file_name()))?;
        }
    }
    fs::create_dir(dest.join("licenses"))?;
    fs::write(
        dest.join(CATALOG_LICENSE),
        include_bytes!("../assets/catalog/LICENSE.txt"),
    )?;
    fs::write(dest.join(TG_LICENSE), include_bytes!("../src/tg/LICENSE"))?;
    fs::write(
        dest.join("versions.json"),
        serde_json::to_vec_pretty(&versions()?)?,
    )?;
    fs::create_dir_all(dest.join("assets/logo"))?;
    fs::write(
        dest.join("assets/logo/chimera.svg"),
        include_bytes!("../assets/logo/chimera.svg"),
    )?;
    fs::write(
        dest.join("assets/logo/chimera.ico"),
        include_bytes!("../assets/logo/chimera.ico"),
    )?;
    fs::copy(exe, dest.join(EXE))?;
    update::write_manifests(dest, &date)
}

fn archive<W: Write + Seek>(dir: &Path, out: W) -> Result<()> {
    let manifest = fs::read_to_string(dir.join("manifest.txt"))?;
    let mut zip = zip::ZipWriter::new(out);
    for name in manifest.lines().chain(["manifest.txt"]) {
        ensure!(
            resource(name)
                || matches!(
                    name,
                    EXE | CATALOG_LICENSE
                        | TG_LICENSE
                        | "manifest.txt"
                        | "versions.json"
                        | "data-manifest.json"
                ),
            "Unexpected release file {name}"
        );
        let mode = if name == EXE { 0o755 } else { 0o644 };
        let options = SimpleFileOptions::default()
            .system(zip::System::Unix)
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(mode);
        zip.start_file(name, options)?;
        io::copy(&mut File::open(dir.join(name))?, &mut zip)?;
    }
    zip.finish()?;
    Ok(())
}

// Ask Cargo for the actual executable rather than guessing its location
// under CARGO_TARGET_DIR or picking up a stale build of the other flavor.
fn build(root: &Path) -> Result<PathBuf> {
    let mut cargo = Command::new(env!("CARGO"));
    cargo.current_dir(root).stderr(Stdio::inherit()).args([
        "build",
        "--locked",
        "--release",
        "--bin",
        "chimera",
        "--message-format=json-render-diagnostics",
    ]);
    if !cfg!(feature = "desktop") {
        cargo.arg("--no-default-features");
    }
    let output = cargo.output()?;
    ensure!(output.status.success(), "Cargo failed to build Chimera");
    for line in output
        .stdout
        .split(|&c| c == b'\n')
        .rev()
        .filter(|l| !l.is_empty())
    {
        let msg = serde_json::from_slice::<serde_json::Value>(line)?;
        if msg["reason"] == "compiler-artifact"
            && msg["target"]["name"] == "chimera"
            && msg["target"]["kind"][0] == "bin"
        {
            return Ok(msg["executable"]
                .as_str()
                .context("Missing executable path")?
                .into());
        }
    }
    anyhow::bail!("Cargo did not report the Chimera executable")
}

fn main() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let binary = build(root)?;
    let staging = tempfile::tempdir()?;
    stage(root, staging.path(), &binary)?;
    let dist = root.join("target/dist");
    fs::create_dir_all(&dist)?;
    let target = dist.join(update::asset_name(VERSION));
    let mut out = tempfile::NamedTempFile::new_in(&dist)?;
    archive(staging.path(), out.as_file_mut())?;
    // Apply the same checks as a client downloading the archive. Keep the
    // previous ZIP intact on any failure, including a bad data manifest.
    update::verify_package(&fs::read(out.path())?, VERSION)?;
    out.persist(&target)?;
    println!("{}", target.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Read};

    #[test]
    fn resources_are_limited_to_portable_defaults() {
        for name in [
            "strategies/default.txt",
            "data/tgproxy.json",
            "bin/chimera.exe",
            "config.json",
            "lists/.local.txt",
            "lists/../../etc/passwd",
            "lists/a\\b.txt",
            "lists/a:secret.txt",
            "strategies/hostlists/list-general-user.txt",
            "strategies/hostlists/ipset-all.txt",
            "release-notes/notes.private.md",
            "themes/config.json",
            "modules/dns_providers.user.json",
        ] {
            assert!(!resource(name), "{name}");
        }
        for name in [
            "strategies/general.txt",
            "strategies/hostlists/list-exclude-user.txt",
            "lists/youtube.txt",
            "themes/licenses/nord.txt",
            "release-notes/1.0.5.ru.md",
        ] {
            assert!(resource(name), "{name}");
        }
    }

    #[test]
    fn archive_rejects_runtime_state_even_if_listed_in_manifest() -> Result<()> {
        let staging = tempfile::tempdir()?;
        fs::write(staging.path().join("config.json"), b"{}")?;
        fs::write(staging.path().join("manifest.txt"), b"config.json\n")?;
        let result = archive(staging.path(), Cursor::new(Vec::new()));
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Unexpected release file")
        );
        Ok(())
    }

    #[test]
    fn portable_build_matches_manifest_and_uses_committed_defaults() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let dest = tempfile::tempdir()?;
        let dir = dest.path();
        stage(root, dir, &root.join("LICENSE"))?;
        let mut bytes = Cursor::new(Vec::new());
        archive(dir, &mut bytes)?;
        update::verify_package(bytes.get_ref(), VERSION)?;
        assert!(update::verify_package(bytes.get_ref(), "0.0.0-wrong-version").is_err());
        let mut zip = zip::ZipArchive::new(bytes)?;
        let manifest = fs::read_to_string(dir.join("manifest.txt"))?;
        assert_eq!(
            zip.file_names()
                .map(|name| name.map(|s| s.into_owned()))
                .collect::<Result<BTreeSet<_>, _>>()?,
            manifest
                .lines()
                .chain(["manifest.txt"])
                .map(str::to_owned)
                .collect::<BTreeSet<_>>()
        );
        assert!(zip.by_name("strategies/default.txt").is_err());
        assert_eq!(zip.by_name(EXE)?.unix_mode().unwrap() & 0o777, 0o755);
        for name in ["LICENSE", TG_LICENSE, "versions.json", "data-manifest.json"] {
            assert!(zip.by_name(name)?.size() > 0);
        }
        let mut list = Vec::new();
        zip.by_name("lists/openai.txt")?.read_to_end(&mut list)?;
        ensure!(
            list == git(root, &["show", "HEAD:lists/openai.txt"])?,
            "The package must contain the pristine list from Git"
        );
        let data: serde_json::Value = serde_json::from_reader(zip.by_name("data-manifest.json")?)?;
        assert_eq!(data["rust_version"], VERSION);
        assert!(data["files"]["lists/openai.txt"].is_string());
        assert!(data["files"]["strategies/hostlists/list-exclude-user.txt"].is_null());
        Ok(())
    }
}
