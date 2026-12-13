//! Convert both engine formats in memory first. If one input no longer parses,
//! none of the strategies, host lists or resources are changed.
use crate::components::{
    archive::{Files, safe_name},
    transaction,
};
use crate::winws::strategy::port::{native, parse_bat, profile_label, translate};
use anyhow::{Context as _, Result, ensure};
use std::fs;
use std::path::Path;

const PROFILES: &[(&str, usize)] = &[
    ("GENERAL", 20),
    ("ALT", 30),
    ("ALT2", 31),
    ("ALT3", 32),
    ("ALT4", 33),
    ("ALT5", 34),
    ("ALT6", 35),
    ("ALT7", 36),
    ("ALT8", 37),
    ("ALT9", 38),
    ("ALT10", 39),
    ("ALT11", 40),
    ("ALT12", 41),
    ("ALT13", 42),
    ("ALT14", 43),
    ("FAKE TLS AUTO", 50),
    ("FAKE TLS AUTO ALT", 51),
    ("FAKE TLS AUTO ALT2", 52),
    ("FAKE TLS AUTO ALT3", 53),
    ("FAKE TLS AUTO ALT4", 54),
    ("SIMPLE FAKE", 60),
    ("SIMPLE FAKE ALT", 61),
    ("SIMPLE FAKE ALT2", 62),
    ("EXP", 70),
];

fn render(args: &[String], header: &str) -> Vec<u8> {
    let mut text = header.to_owned();
    let preamble = args
        .iter()
        .take_while(|line| {
            line.starts_with("--wf-")
                || line.starts_with("--lua-init=")
                || line.starts_with("--blob=")
        })
        .count();
    for line in &args[..preamble] {
        text.push_str(line);
        text.push('\n');
    }
    for (i, profile) in args[preamble..].split(|a| a == "--new").enumerate() {
        if i != 0 {
            text.push_str("--new\n");
        }
        text.push_str(&format!(
            "\n# --- профиль {}: {} ---\n",
            i + 1,
            profile_label(profile)
        ));
        for arg in profile {
            text.push_str(arg);
            text.push('\n');
        }
    }
    text.into_bytes()
}

pub fn regenerate(src: &Path, out: &Path) -> Result<usize> {
    let mut files = Files::new();
    let mut matched = false;
    for &(name, order) in PROFILES {
        let id = name.to_lowercase().replace(' ', "-");
        let bat = if name == "GENERAL" {
            "general.bat".to_owned()
        } else {
            format!("general ({name}).bat")
        };
        let path = src.join(&bat);
        if !path.is_file() {
            continue;
        }
        ensure!(!path.is_symlink(), "Unexpected link: {bat}");
        let text = fs::read_to_string(path)?;
        let original =
            parse_bat(text.trim_start_matches('\u{feff}')).with_context(|| bat.clone())?;
        if native(&original) {
            let text = format!(
                "# name: {name}\n# desc: Flowseal · zapret2\n# source: Flowseal \"{bat}\"\n# order: {order}\n\n{}\n",
                original.join("\n")
            );
            let rel = format!("{id}.txt");
            if fs::read_to_string(out.join(&rel)).ok().as_deref() != Some(&text) {
                files.insert(rel, text.into_bytes());
            }
            matched = true;
            continue;
        }
        let translated = translate(&original.iter().map(String::as_str).collect::<Vec<_>>())
            .with_context(|| bat.clone())?;
        matched = true;
        for (rel, args) in [
            (format!("{id}.txt"), translated),
            (format!("winws1/{id}.txt"), original),
        ] {
            let previous = fs::read_to_string(out.join(&rel)).unwrap_or_default();
            if previous
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .eq(args.iter().map(String::as_str))
            {
                continue;
            }
            let existing = previous
                .lines()
                .take_while(|line| line.starts_with('#') || line.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            let header = if existing.contains("# name:") {
                format!("{existing}\n")
            } else {
                format!(
                    "# name: {name}\n# desc: Flowseal\n# source: Flowseal \"{bat}\"\n# order: {order}\n\n"
                )
            };
            files.insert(rel, render(&args, &header));
        }
    }
    ensure!(matched, "No supported Flowseal strategies");
    let mut pairs = vec![(".service/hosts".to_owned(), "hosts/flowseal.txt".to_owned())];
    for name in [
        "list-general.txt",
        "list-google.txt",
        "list-exclude.txt",
        "ipset-exclude.txt",
    ] {
        pairs.push((format!("lists/{name}"), format!("hostlists/{name}")));
    }
    for dir in ["bin", "lists", ".service"] {
        ensure!(!src.join(dir).is_symlink(), "Unexpected link: {dir}");
    }
    if src.join("bin").is_dir() {
        for file in fs::read_dir(src.join("bin"))? {
            let name = file?.file_name().to_string_lossy().to_string();
            if name.ends_with(".bin")
                && safe_name(&name)
                && !(name.starts_with("ACTIVE_") && out.join("assets").join(&name).exists())
            {
                pairs.push((format!("bin/{name}"), format!("assets/{name}")));
            }
        }
    }
    let mut count = 0;
    for (from, to) in pairs {
        let path = src.join(&from);
        if !path.is_file() {
            continue;
        }
        ensure!(!path.is_symlink(), "Unexpected link: {from}");
        let bytes = if to.ends_with(".txt") {
            fs::read_to_string(path)?.replace("\r\n", "\n").into_bytes()
        } else {
            fs::read(path)?
        };
        if fs::read(out.join(&to)).is_ok_and(|old| old == bytes) {
            continue;
        }
        files.insert(to, bytes);
        count += 1;
    }
    if !files.is_empty() {
        transaction::replace(out, files, vec![])?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_engines_generated_without_overwriting_user_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let src = dir.path().join("upstream");
        let out = dir.path().join("strategies");
        fs::create_dir_all(src.join("bin"))?;
        fs::create_dir_all(src.join("lists"))?;
        fs::create_dir_all(out.join("assets"))?;
        fs::write(src.join("bin/ACTIVE_GAME_UDP.bin"), b"remote")?;
        fs::write(out.join("assets/ACTIVE_GAME_UDP.bin"), b"local")?;
        fs::write(src.join("lists/list-general.txt"), b"one")?;
        fs::write(src.join("lists/list-general-user.txt"), b"forbidden")?;
        fs::write(
            src.join("general.bat"),
            "--wf-tcp=443 --filter-tcp=443 --dpi-desync=multisplit --dpi-desync-split-pos=1",
        )?;
        assert_eq!(regenerate(&src, &out)?, 1);
        assert!(fs::read_to_string(out.join("general.txt"))?.contains("--lua-desync="));
        assert!(fs::read_to_string(out.join("winws1/general.txt"))?.contains("--dpi-desync="));
        assert_eq!(fs::read(out.join("assets/ACTIVE_GAME_UDP.bin"))?, b"local");
        assert!(!out.join("hostlists/list-general-user.txt").exists());
        fs::write(src.join("general (ALT).bat"), "--unknown")?;
        fs::write(src.join("lists/list-general.txt"), b"two")?;
        assert!(regenerate(&src, &out).is_err());
        assert_eq!(fs::read(out.join("hostlists/list-general.txt"))?, b"one");
        Ok(())
    }
}
