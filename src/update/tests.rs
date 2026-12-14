use super::*;
use std::io::{Cursor, Write};
use zip::{ZipWriter, write::SimpleFileOptions};

pub(super) fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in entries {
        writer
            .start_file(*name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn release(tag: &str) -> Value {
    let name = asset_name(tag.strip_prefix('v').unwrap_or(tag));
    json!({"tag_name":tag,"assets":[{"name":name,
        "browser_download_url":format!("{REPO}/releases/download/{tag}/{name}"),
        "digest":format!("sha256:{}","e".repeat(64))}]})
}

#[test]
fn new_archives_use_platform_names_and_keep_the_original_release_readable() {
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let flavor = if cfg!(feature = "desktop") {
        ""
    } else {
        "-cli"
    };
    assert_eq!(
        asset_name("2.0.1"),
        format!("Chimera-2.0.1-{platform}{flavor}.zip")
    );
    let old_name = format!("Chimera-2.0.0-rust-{platform}{flavor}.zip");
    let mut old = release("v2.0.0");
    old["assets"][0]["name"] = json!(old_name);
    old["assets"][0]["browser_download_url"] =
        json!(format!("{REPO}/releases/download/v2.0.0/{old_name}"));
    let mut releases = vec![old];
    assert!(best_release(&releases, false).unwrap().2.verified());
    releases.push(release("v2.0.1"));
    let (version, _, asset) = best_release(&releases, false).unwrap();
    assert_eq!(version, Version::new(2, 0, 1));
    assert!(asset.verified());
}

#[test]
fn matches_only_our_native_flavor_and_channel() {
    let mut draft = release("v5.0.0");
    draft["draft"] = json!(true);
    let mut python = release("v6.0.0");
    python["assets"][0]["name"] = json!("Chimera-6.0.0-win64.zip");
    let items = [
        release("v2.0.0-beta.3"),
        release("v2.0.0-beta.12"),
        release("v1.9.9"),
        release("v1.11.0"),
        draft,
        python,
        release("data-2026.01.01"),
    ];
    let stable = best_release(&items, false).unwrap();
    assert_eq!(stable.0.to_string(), "1.11.0");
    assert!(stable.2.verified());
    assert_eq!(
        best_release(&items, true).unwrap().0.to_string(),
        "2.0.0-beta.12"
    );
}

#[test]
fn refuses_missing_digest_or_external_download_url() {
    for field in ["digest", "browser_download_url"] {
        let mut r = release("v2.0.0");
        r["assets"][0][field] = json!("https://example.invalid/archive.zip");
        let records = [r];
        let asset = best_release(&records, false).unwrap().2;
        assert!(!asset.verified());
        assert!(asset.download(32, |_| {}).is_err());
    }
}

#[test]
fn release_notes_localized_with_numeric_dev_and_ru_fallback() {
    let dir = tempfile::tempdir().unwrap();
    for (name, notes) in [
        ("1.2.0.ru.md", "old"),
        ("1.10.0.ru.md", " рус "),
        ("1.10.0.en.md", "en"),
        ("not-semver.ru.md", "bad"),
    ] {
        fs::write(dir.path().join(name), notes).unwrap();
    }
    let info = release_notes(dir.path(), "dev", "en");
    assert_eq!(info["notes"], "en");
    assert_eq!(info["version"], "1.10.0");
    assert_eq!(release_notes(dir.path(), "1.10.0", "ru")["notes"], "рус");
    assert_eq!(release_notes(dir.path(), "v1.2.0", "en")["notes"], "old");
    assert!(release_notes(dir.path(), "../1.2.0", "en")["url"].is_null());
}

#[test]
fn state_is_local_and_no_asset_links_are_disclosed() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Context::new(dir.path().into());
    let info = run(&ctx, &["update".into(), "state".into()]).unwrap();
    assert_eq!(info["frozen"], false);
    assert_eq!(info["installable"], false);
    assert!(info.get("asset").is_none());
    assert_eq!(info["stage"], "idle");
    assert!(!packaged(&ctx));
    assert!(data::run(&ctx, true).is_err());
    assert!(dir.path().read_dir().unwrap().next().is_none());
}

#[test]
fn rejects_aliases_escapes_and_archive_expansion() {
    for name in [
        "/tmp/p", "./p", "../p", "a/../p", "C:/p", "\\tmp\\p", "p:stream", "p.", "P ", "con.txt",
        "LPT9", "a//p",
    ] {
        assert!(!files::safe_name(name), "{name}");
    }
    assert!(files::unpack(&zip(&[("lists/a.txt", b"x"), ("lists/A.txt", b"x")]), 100).is_err());
    assert!(files::unpack(&zip(&[("a", b"1234"), ("b", b"1234")]), 7).is_err());
    assert!(files::unpack(&zip(&[("../untrusted", b"xx")]), 100).is_err());
}

#[cfg(unix)]
#[test]
fn symlink_in_parent_path_is_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let unrelated = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(unrelated.path(), dir.path().join("lists")).unwrap();
    assert!(files::target(dir.path(), "lists/news.txt").is_err());
}

#[test]
fn transaction_rolls_back_replacements_additions_and_deletions() {
    let dir = tempfile::tempdir().unwrap();
    let replaced = dir.path().join("replaced");
    let added = dir.path().join("added");
    let deleted = dir.path().join("deleted");
    fs::write(&replaced, b"before").unwrap();
    fs::write(&deleted, b"keep").unwrap();
    let mut tx = files::Transaction::new(dir.path()).unwrap();
    tx.backup(&replaced).unwrap();
    tx.backup(&deleted).unwrap();
    let err = tx.commit(|tx| {
        tx.change(&added, Some(b"new"), false)?;
        tx.change(&replaced, Some(b"after"), false)?;
        tx.change(&deleted, None, false)?;
        bail!("locked")
    });
    assert!(err.is_err());
    assert_eq!(fs::read(replaced).unwrap(), b"before");
    assert_eq!(fs::read(deleted).unwrap(), b"keep");
    assert!(!added.exists());
}

#[test]
fn rejects_duplicate_zip_members_before_name_map_collapses_them() {
    let mut bundle = zip(&[("lists/a.txt", b"old"), ("lists/b.txt", b"new")]);
    let pattern = b"lists/b.txt";
    while let Some(pos) = bundle.windows(pattern.len()).position(|s| s == pattern) {
        bundle[pos + 6] = b'a';
    }
    assert!(files::unpack(&bundle, 1024).is_err());
}

#[test]
fn human_data_preview_distinguishes_kept_files_and_minimum_version() {
    let dir = tempfile::tempdir().unwrap();
    let mut ctx = Context::new(dir.path().into());
    let info = json!({"current":"2026.01.01","latest":"2026.10.10","update":true,"installable":false,"min_app":"2.0.0",
    "plan":{"add":[],"update":["lists/a.txt"],"keep":["lists/b.txt"]}});
    for lang in ["ru", "en"] {
        ctx.lang = lang.into();
        let text = render(&ctx, "data", "check", &info);
        assert!(text.contains("2026.10.10") && text.contains("2.0.0"));
        assert!(text.contains("lists/b.txt") && !text.contains("lists/a.txt"));
        assert!(!text.contains('{'));
    }
}

#[test]
fn edits_after_preparation_cancel_the_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("list");
    fs::write(&path, b"before").unwrap();
    let mut tx = files::Transaction::new(dir.path()).unwrap();
    tx.backup(&path).unwrap();
    fs::write(&path, b"edited").unwrap();
    let result = tx.commit(|tx| tx.change(&path, Some(b"replacement"), false));
    assert!(result.is_err());
    assert_eq!(fs::read(path).unwrap(), b"edited");
}
