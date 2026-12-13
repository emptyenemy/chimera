use super::*;
#[cfg(not(target_os = "macos"))]
use flate2::{Compression, write::GzEncoder};
use sha2::{Digest, Sha256};
use std::io::{Cursor, Write};
use zip::write::SimpleFileOptions;

fn sha(data: &[u8]) -> String {
    crate::hex(&Sha256::digest(data))
}

fn zip_file(paths: &[&str]) -> Result<Vec<u8>> {
    let mut zip = zip::ZipWriter::new(Cursor::new(vec![]));
    for name in paths {
        zip.start_file(*name, SimpleFileOptions::default())?;
        zip.write_all(name.as_bytes())?;
    }
    Ok(zip.finish()?.into_inner())
}

#[test]
#[cfg(not(target_os = "macos"))]
fn windows_bundle_verifies_hash_and_includes_only_required_architecture() -> Result<()> {
    let ctx = Context::new(PathBuf::new());
    let s = spec(&ctx, "winws")?;
    let paths = [
        "a/binaries/windows-x86_64/winws2.exe",
        "a/binaries/windows-x86_64/WinDivert.dll",
        "a/binaries/windows-x86_64/WinDivert64.sys",
        "a/binaries/windows-x86_64/cygwin1.dll",
        "a/lua/zapret-lib.lua",
        "a/lua/zapret-antidpi.lua",
        "a/init.d/windivert.filter.examples/test.txt",
        "a/binaries/linux-x86_64/nfqws2",
        "a/binaries/windows-x86_64/other.exe",
        "a/binaries/windows-x86/winws2.exe",
        "a/lua/..\\other.lua",
        "a/lua/other.txt",
    ];
    let bytes = zip_file(&paths)?;
    let files = archive::verify(&ctx, s, s.pin, &sha(&bytes), &bytes, true)?;
    assert_eq!(files.len(), 7);
    assert_eq!(files["winws2.exe"], paths[0].as_bytes());
    assert!(files.contains_key("windivert.filter/test.txt"));
    assert!(archive::verify(&ctx, s, s.pin, &sha(b"wrong"), &bytes, true).is_err());
    let bytes = zip_file(&paths[1..])?;
    assert!(archive::verify(&ctx, s, s.pin, &sha(&bytes), &bytes, true).is_err());
    Ok(())
}

#[test]
fn duplicate_targets_and_invalid_paths_are_rejected() -> Result<()> {
    let ctx = Context::new(PathBuf::new());
    let s = spec(&ctx, "singbox")?;
    let bytes = zip_file(&["a/sing-box.exe", "b/sing-box.exe", "a/libcronet.dll"])?;
    assert!(archive::verify(&ctx, s, "v1", &sha(&bytes), &bytes, true).is_err());
    for name in [
        "..", "C:", "x\\y.txt", "/bin", "a/b", "a.", "con", "nul.dll", "com3.txt", "...",
    ] {
        assert!(!archive::safe_name(name), "{name}");
    }
    Ok(())
}

#[test]
#[cfg(not(target_os = "macos"))]
fn linux_tar_and_zip_have_the_expected_files() -> Result<()> {
    let ctx = Context::new(PathBuf::new());
    let mut tar = tar::Builder::new(GzEncoder::new(vec![], Compression::fast()));
    for path in ["a/sing-box", "a/libcronet.so", "a/readme.md"] {
        let mut header = tar::Header::new_gnu();
        header.set_size(path.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, path, path.as_bytes())?;
    }
    let bytes = tar.into_inner()?.finish()?;
    let s = spec(&ctx, "singbox")?;
    let files = archive::verify(&ctx, s, s.pin, &sha(&bytes), &bytes, false)?;
    assert_eq!(files.len(), 2);
    assert_eq!(files["libcronet.so"], b"a/libcronet.so");
    let bytes = zip_file(&[
        "a/binaries/linux-x86_64/nfqws",
        "a/binaries/windows-x86_64/winws.exe",
    ])?;
    let s = spec(&ctx, "winws1")?;
    let files = archive::verify(&ctx, s, s.pin, &sha(&bytes), &bytes, false)?;
    assert_eq!(files.len(), 1);
    assert!(files.contains_key("nfqws"));
    Ok(())
}

#[test]
fn resolution_requires_a_digest_for_the_selected_release_asset() -> Result<()> {
    let ctx = Context::new(PathBuf::new());
    let s = spec(&ctx, "singbox")?;
    let expected = (s.pin.to_owned(), s.sha256.to_owned());
    assert_eq!(resolve(&ctx, s, "pinned", |_| unreachable!())?, expected);
    assert_eq!(resolve(&ctx, s, s.pin, |_| unreachable!())?, expected);
    assert!(resolve(&ctx, s, "../untrusted", |_| unreachable!()).is_err());
    let tag = "v1.30.0";
    let digest = sha(b"data");
    let release = json!({"tag_name":tag,"assets":[{"name":s.asset(tag),"digest":format!("sha256:{digest}")}]});
    assert_eq!(
        resolve(&ctx, s, "latest", |uri| {
            assert_eq!(uri, "latest");
            Ok(release.clone())
        })?,
        (tag.into(), digest)
    );
    assert!(
        resolve(&ctx, s, tag, |uri| {
            assert_eq!(uri, "tags/v1.30.0");
            Ok(json!({"tag_name":tag}))
        })
        .is_err()
    );
    assert!(resolve(&ctx, s, "v1.2.3", |_| Ok(release)).is_err());
    assert!(resolve(&ctx,s,"latest",|_|Ok(json!({"tag_name":s.pin,"assets":[{"name":s.asset(s.pin),"digest":format!("sha256:{}",sha(b"other"))}]}))).is_err());
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn bundle(s: Spec) -> archive::Files {
    s.required(WINDOWS)
        .iter()
        .map(|&name| (name.to_owned(), name.as_bytes().to_vec()))
        .collect()
}

#[test]
#[cfg(not(target_os = "macos"))]
fn reinstall_keeps_foreign_files_and_removes_only_managed_entries() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ctx = Context::new(dir.path().into());
    let s = spec(&ctx, "winws")?;
    let root = s.root(&ctx);
    let mut first = bundle(s);
    first.insert("lua/retired.lua".into(), b"old".to_vec());
    transaction::install(&root, s, s.pin, first)?;
    assert_eq!(installed(&ctx, s.name).unwrap()["source"], "pinned");
    assert!(!ensure(&ctx, s.name)?);
    let meta = root.join(META);
    let mut tampered = read_json(&meta, Value::Null)?;
    tampered["files"]
        .as_array_mut()
        .unwrap()
        .extend([json!("local.txt"), json!("../../outside")]);
    write_json(&meta, &tampered)?;
    fs::write(root.join("local.txt"), b"local")?;
    fs::write(ctx.root.join("outside"), b"outside")?;
    transaction::install(&root, s, "v1.2.20", bundle(s))?;
    assert_eq!(installed(&ctx, s.name).unwrap()["version"], "v1.2.20");
    assert_eq!(fs::read(root.join("local.txt"))?, b"local");
    assert_eq!(fs::read(ctx.root.join("outside"))?, b"outside");
    assert!(!root.join("lua/retired.lua").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_ne!(
            fs::metadata(root.join("nfqws2"))?.permissions().mode() & 0o111,
            0
        );
    }
    fs::remove_file(root.join(META))?;
    assert_eq!(installed(&ctx, s.name).unwrap()["source"], "manual");
    assert!(!ensure(&ctx, s.name)?);
    fs::remove_file(root.join("lua/zapret-lib.lua"))?;
    assert!(installed(&ctx, s.name).is_none());
    Ok(())
}

#[test]
fn invalid_destination_cannot_partially_replace_a_release() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("a"), b"old")?;
    fs::create_dir(dir.path().join("b"))?;
    let files =
        archive::Files::from([("a".into(), b"new".to_vec()), ("b".into(), b"new".to_vec())]);
    assert!(transaction::replace(dir.path(), files, vec![]).is_err());
    assert_eq!(fs::read(dir.path().join("a"))?, b"old");
    Ok(())
}

#[cfg(unix)]
#[test]
fn refuses_symlink_destinations() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("bin");
    fs::create_dir(&root)?;
    std::os::unix::fs::symlink(dir.path(), root.join("lua"))?;
    let files = archive::Files::from([("lua/a.lua".into(), b"new".to_vec())]);
    assert!(transaction::replace(&root, files, vec![]).is_err());
    assert!(!dir.path().join("a.lua").exists());
    Ok(())
}

#[test]
#[cfg(not(target_os = "macos"))]
fn check_merges_cached_versions_and_reports_individual_errors() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ctx = Context::new(dir.path().into());
    let s = spec(&ctx, "winws")?;
    assert!(check_due(&ctx));
    transaction::install(&s.root(&ctx), s, "v1.0.9", bundle(s))?;
    let state = check_with(&ctx, &[s], |_| Ok(json!({"tag_name":"v1.0.10"})))?;
    assert!(!check_due(&ctx));
    assert_eq!(state["items"][0]["update"], true);
    let state = check_with(&ctx, SPECS, |s| match s.name {
        "winws" => bail!("offline"),
        "tgproxy" => unreachable!(),
        _ => Ok(json!({"tag_name":"v2.0"})),
    })?;
    assert_eq!(state["items"][0]["latest"], "v1.0.10");
    assert_eq!(state["items"][0]["check_error"], "offline");
    assert_eq!(state["items"][1]["latest"], "v2.0");
    assert!(status(&ctx)["items"][0]["check_error"].is_null());
    Ok(())
}

#[test]
fn local_status_and_builtin_engine_need_no_network_or_directories() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ctx = Context::new(dir.path().into());
    let data = run(&ctx, &["components".into(), "state".into()])?;
    assert_eq!(data["items"][0]["present"], false);
    assert_eq!(
        data["items"].as_array().unwrap().last().unwrap()["builtin"],
        true
    );
    assert_eq!(install(&ctx, "tgproxy", "pinned")?["source"], "builtin");
    assert!(install(&ctx, "tgproxy", "unsupported").is_err());
    assert!(install(&ctx, "../unsafe", "latest").is_err());
    assert!(check(&ctx, Some("unknown")).is_err());
    assert_eq!(fs::read_dir(dir.path())?.count(), 0);
    Ok(())
}

#[test]
fn no_background_install_and_readable_output() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut ctx = Context::new(dir.path().into());
    maintain(&ctx)?;
    assert_eq!(fs::read_dir(dir.path())?.count(), 0);
    let args = ["components".into(), "state".into()];
    assert!(render(&ctx, &args, &status(&ctx)).contains("не установлен"));
    ctx.lang = "en".into();
    assert!(render(&ctx, &args, &status(&ctx)).contains("built-in"));
    let single =
        json!({"name":"winws","version":"v1","latest":"v2","update":true,"restart_error":"failed"});
    let text = render(&ctx, &args, &single);
    assert!(text.contains("v1 → v2"));
    assert!(text.contains("failed"));
    let args = ["sources".into(), "versions".into()];
    assert!(render(&ctx, &args, &run(&ctx, &args)?).contains("zapret2"));
    Ok(())
}

#[test]
fn mac_zip_only_installs_the_engine_from_the_expected_payload() -> Result<()> {
    let ctx = Context::new(PathBuf::new());
    let bytes = zip_file(&[
        "ZapretMac.app/Contents/Resources/Payload/bin/utunws",
        "unrelated/bin/utunws",
        "ZapretMac.app/Contents/Resources/Payload/install.sh",
    ])?;
    let bundle = archive::verify(
        &ctx,
        MAC_ZAPRET,
        MAC_ZAPRET.pin,
        &sha(&bytes),
        &bytes,
        false,
    )?;
    assert_eq!(bundle.len(), 1);
    assert!(bundle.contains_key("utunws"));
    assert!(archive::verify(&ctx, MAC_ZAPRET, MAC_ZAPRET.pin, "invalid", &bytes, false).is_err());
    Ok(())
}

#[test]
fn verify_downloaded_release_assets_when_provided() -> Result<()> {
    let Some(input) = std::env::var_os("CHIMERA_TEST_ARCHIVES") else {
        return Ok(());
    };
    let root = PathBuf::from(input);
    let ctx = Context::new(root.clone());
    for spec in SPECS
        .iter()
        .copied()
        .filter(|s| !s.builtin())
        .chain([MAC_ZAPRET])
    {
        let archive = root.join(spec.asset(spec.pin));
        let raw = std::fs::read(&archive).with_context(|| archive.display().to_string())?;
        archive::verify(
            &ctx,
            spec,
            spec.pin,
            spec.sha256,
            &raw,
            WINDOWS && spec.repo != MAC_ZAPRET.repo,
        )?;
        if spec.name.starts_with("winws") && spec.repo != MAC_ZAPRET.repo {
            archive::verify(&ctx, spec, spec.pin, spec.sha256, &raw, !WINDOWS)?;
        }
    }
    Ok(())
}
