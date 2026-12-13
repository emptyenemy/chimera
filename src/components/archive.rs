//! Only consume known payloads, never extract archive paths directly.
use super::{Context, Spec};
use anyhow::{Result, ensure};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{Cursor, Read};

pub(super) type Files = BTreeMap<String, Vec<u8>>;
const MAX_UNPACKED: u64 = 512 << 20;

pub(super) fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 240
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_+.".contains(&c))
        && !matches!(
            name.split('.')
                .next()
                .unwrap()
                .to_ascii_uppercase()
                .as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        )
}

pub(super) fn managed(s: Spec, rel: &str, windows: bool) -> bool {
    if s.required(windows).contains(&rel) {
        return true;
    }
    if s.name != "winws" {
        return false;
    }
    match rel.split_once('/') {
        Some(("lua", leaf)) => leaf.ends_with(".lua") && safe_name(leaf),
        Some(("windivert.filter", leaf)) => windows && leaf.ends_with(".txt") && safe_name(leaf),
        _ => false,
    }
}

fn pick(s: Spec, path: &str, windows: bool) -> Option<String> {
    if s.repo == "Flowseal/zapret-mac-discord-youtube" {
        return (path == "ZapretMac.app/Contents/Resources/Payload/bin/utunws")
            .then(|| "utunws".to_owned());
    }
    let platform = if windows {
        "windows-x86_64"
    } else if cfg!(target_arch = "aarch64") {
        "linux-arm64"
    } else {
        "linux-x86_64"
    };
    let parts = path
        .strip_prefix("./")
        .unwrap_or(path)
        .split('/')
        .collect::<Vec<_>>();
    if !parts.iter().all(|part| safe_name(part)) {
        return None;
    }
    let rel = match (s.name, parts.as_slice()) {
        ("winws" | "winws1", [_, "binaries", arch, file]) if arch == &platform => file.to_string(),
        ("winws", [_, "lua", file]) => format!("lua/{file}"),
        ("winws", [_, "init.d", "windivert.filter.examples", file]) => {
            format!("windivert.filter/{file}")
        }
        ("singbox", [.., file]) => file.to_string(),
        _ => return None,
    };
    managed(s, &rel, windows).then_some(rel)
}

fn add(files: &mut Files, rel: String, reader: impl Read, budget: &mut u64) -> Result<()> {
    ensure!(
        !files.keys().any(|f| f.eq_ignore_ascii_case(&rel)),
        "Duplicate archive member: {rel}"
    );
    let mut body = Vec::new();
    let n = reader.take(*budget + 1).read_to_end(&mut body)? as u64;
    ensure!(n <= *budget, "Archive exceeds unpacked size limit");
    *budget -= n;
    files.insert(rel, body);
    Ok(())
}

pub(super) fn verify(
    ctx: &Context,
    s: Spec,
    tag: &str,
    digest: &str,
    bytes: &[u8],
    windows: bool,
) -> Result<Files> {
    ensure!(
        crate::hex(&Sha256::digest(bytes)) == digest,
        "{}",
        s.error(ctx, "sha_mismatch", tag)
    );
    let mut files = Files::new();
    let mut budget = MAX_UNPACKED;
    if s.name == "singbox" && !windows {
        let mut archive = tar::Archive::new(GzDecoder::new(bytes).take(MAX_UNPACKED));
        for part in archive.entries()? {
            let part = part?;
            if !part.header().entry_type().is_file() {
                continue;
            }
            if let Some(rel) = pick(s, &part.path()?.to_string_lossy(), windows) {
                add(&mut files, rel, part, &mut budget)?;
            }
        }
    } else {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
        for i in 0..archive.len() {
            let part = archive.by_index(i)?;
            if !part.is_file() || part.is_symlink() {
                continue;
            }
            if let Some(rel) = pick(s, &part.name()?, windows) {
                add(&mut files, rel, part, &mut budget)?;
            }
        }
    }
    ensure!(
        s.required(windows)
            .iter()
            .all(|&rel| files.get(rel).is_some_and(|b| !b.is_empty())),
        "{}",
        s.error(ctx, "incomplete", tag)
    );
    Ok(files)
}
