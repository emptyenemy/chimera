use super::*;
use crate::atomic_write;
use std::fs;
use tempfile::{TempDir, tempdir};

fn profile() -> (TempDir, Context) {
    let temp = tempdir().unwrap();
    let ctx = Context::new(temp.path().to_path_buf());
    (temp, ctx)
}
fn call(ctx: &Context, args: &[&str]) -> Result<Value> {
    run(
        ctx,
        &args.iter().copied().map(str::to_owned).collect::<Vec<_>>(),
    )
}

#[test]
fn defaults_catalog_and_offline_reads_do_not_write() {
    let (_temp, ctx) = profile();
    assert_eq!(
        call(&ctx, &["config", "get", "theme"]).unwrap(),
        json!({"key":"theme","value":"system"})
    );
    assert_eq!(call(&ctx, &["lang", "show"]).unwrap()["setting"], "auto");
    let payload = call(&ctx, &["lang", "catalog", "en"]).unwrap();
    assert_eq!(
        payload["plural"]["ru"]["categories"],
        json!(["one", "few", "many", "other"])
    );
    assert!(
        payload["catalog"]["msg.backup.confirm_required"]
            .as_str()
            .unwrap()
            .contains("--confirm")
    );
    assert!(call(&ctx, &["lang", "catalog", "de"]).is_err());
    assert_eq!(call(&ctx, &["config", "backups"]).unwrap(), json!([]));
    assert!(!ctx.data.exists());
}

#[test]
fn config_batch_is_atomic_and_restricts_cli_fields() {
    let (_temp, ctx) = profile();
    let path = ctx.root.join("config.json");
    write_json(&path, &json!({"theme":"light","unknown":"private"})).unwrap();
    let before = fs::read(&path).unwrap();
    for patch in [
        json!({"theme":"dark","lang":"zz"}),
        json!({"auto_elevate":"false"}),
        json!({"autotune_steps":["dns","dns"]}),
        json!({"autotune_exclude":{"proxy":["foo"]}}),
        json!({"ui_port":0}),
        json!({"appearance":{"bogus":true}}),
    ] {
        assert!(set_values(&ctx, &patch).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    assert!(call(&ctx, &["config", "set", "interface", "tui"]).is_err());
    assert!(call(&ctx, &["config", "get", "unknown"]).is_err());
    assert_eq!(backup::list(&ctx).unwrap(), json!([]));
    let out=set_values(&ctx,&json!({"theme":"dark","autotune_steps":["proxy","strategy"],"autotune_exclude":{"dns":["foo","foo"],"hosts":[]}})).unwrap();
    assert_eq!(out["autotune_steps"], json!(["strategy", "proxy"]));
    assert_eq!(out["autotune_exclude"], json!({"dns":["foo"]}));
    assert!(!out.to_string().contains("private"));
    assert_eq!(load(&ctx).unwrap()["unknown"], "private");
    call(&ctx, &["config", "set", "theme", "dark"]).unwrap();
    assert_eq!(backup::list(&ctx).unwrap().as_array().unwrap().len(), 1);
}

#[test]
fn malformed_file_is_never_overwritten() {
    let (_temp, ctx) = profile();
    let path = ctx.root.join("config.json");
    fs::write(&path, "{").unwrap();
    assert!(call(&ctx, &["lang", "set", "en"]).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "{");
}

#[test]
fn concurrent_writers_merge_changes() {
    let (_temp, ctx) = profile();
    std::thread::scope(|s| {
        s.spawn(|| call(&ctx, &["lang", "set", "en"]).unwrap());
        s.spawn(|| call(&ctx, &["config", "set", "close_to_tray", "false"]).unwrap());
    });
    let config = load(&ctx).unwrap();
    assert_eq!(config["lang"], "en");
    assert_eq!(config["close_to_tray"], false);
    assert_eq!(backup::list(&ctx).unwrap().as_array().unwrap().len(), 2);
}

#[test]
fn appearance_preview_is_read_only_and_apply_snapshots() {
    let (_temp, ctx) = profile();
    let patch = r#"{"theme":"dark","appearance":{"radius":"rounded"},"hue":180}"#;
    let expected = call(&ctx, &["config", "appearance-preview", patch]).unwrap();
    assert!(!ctx.root.join("config.json").exists());
    assert_eq!(
        call(&ctx, &["config", "appearance-apply", patch]).unwrap(),
        expected
    );
    assert_eq!(load(&ctx).unwrap()["appearance"]["accent_source"], "custom");
    assert_eq!(backup::list(&ctx).unwrap()[0]["kind"], "auto");
}

#[test]
fn unconfirmed_restore_does_nothing_inverse_restores_what_was_there() {
    let (_temp, ctx) = profile();
    call(&ctx, &["lang", "set", "en"]).unwrap();
    let backups = backup::list(&ctx).unwrap();
    let id = backups[0]["id"].as_str().unwrap();
    assert_eq!(restore::preview(&ctx, id)["ok"], true);
    let refusal = restore::restore(&ctx, id, false);
    assert_eq!(refusal["errors"].as_array().unwrap().len(), 1);
    assert_eq!(backup::list(&ctx).unwrap(), backups);
    let result = restore::restore(&ctx, id, true);
    assert_eq!(result["restored"], json!(["config"]));
    assert_eq!(load(&ctx).unwrap()["lang"], "auto");
    let inverse = result["backup"].as_str().unwrap();
    assert_eq!(restore::restore(&ctx, inverse, true)["errors"], json!([]));
    assert_eq!(load(&ctx).unwrap()["lang"], "en");
}

#[test]
fn import_absence_and_exact_content_are_reversible() {
    let (_temp, ctx) = profile();
    let id = snapshot(&ctx, &[], &["demo"], "import").unwrap();
    let file = ctx.root.join("lists/demo.txt");
    let content = "# comment\r\nПример.рф\r\nmalformed entry\r\n";
    atomic_write(&file, content.as_bytes()).unwrap();
    let result = restore::restore(&ctx, &id, true);
    assert_eq!(result["errors"], json!([]), "{result}");
    assert!(!file.exists());
    let inverse = result["backup"].as_str().unwrap();
    assert_eq!(restore::restore(&ctx, inverse, true)["errors"], json!([]));
    assert_eq!(fs::read_to_string(file).unwrap(), content);
}

#[test]
fn private_fields_never_enter_diff_or_index() {
    let (_temp, ctx) = profile();
    let path = ctx.data.join("tgproxy.json");
    let token = "42".repeat(16);
    let first = backup::manual(&ctx).unwrap();
    write_json(&path, &json!({"secret":token})).unwrap();
    let second = backup::manual(&ctx).unwrap();
    let (a, b) = (
        first["id"].as_str().unwrap(),
        second["id"].as_str().unwrap(),
    );
    let diff = restore::compare(&ctx, a, b);
    assert_eq!(diff["secrets_changed"], true);
    assert_eq!(diff["sections"][0]["id"], "telegram");
    assert!(!diff.to_string().contains(&token));
    assert!(!backup::list(&ctx).unwrap().to_string().contains(&token));
    let idx = backup::base(&ctx).unwrap().join(b);
    fs::write(idx.join("tgproxy.json"), "{}").unwrap();
    assert_eq!(restore::compare(&ctx, a, b)["ok"], false);
    assert_eq!(restore::preview(&ctx, b)["ok"], false);
    assert!(
        !restore::compare(&ctx, &token, b)
            .to_string()
            .contains(&token)
    );
}

#[test]
fn full_inventory_diff_ignores_case_and_line_endings() {
    let (_temp, ctx) = profile();
    let path = ctx.root.join("lists/Demo.txt");
    atomic_write(&path, b"example.test\n").unwrap();
    let a = backup::manual(&ctx).unwrap();
    fs::remove_file(&path).unwrap();
    atomic_write(&ctx.root.join("lists/demo.txt"), b"example.test\r\n").unwrap();
    let b = backup::manual(&ctx).unwrap();
    let diff = restore::compare(&ctx, a["id"].as_str().unwrap(), b["id"].as_str().unwrap());
    assert_eq!(diff["identical"], true);
    let partial = snapshot(&ctx, &["config"], &[], "auto").unwrap();
    let partial_diff = restore::compare(&ctx, a["id"].as_str().unwrap(), &partial);
    assert_eq!(partial_diff["identical"], false);
    assert!(
        partial_diff["sections"][0]["changes"][1]
            .as_str()
            .unwrap()
            .contains("Demo")
    );
}

#[test]
fn legacy_flat_import_and_corrupt_directories() {
    let (_temp, ctx) = profile();
    let id = "20260401-151701-001-import";
    let dir = backup::base(&ctx).unwrap().join(id);
    write_json(
        &dir.join("config.json"),
        &json!({"theme":"dark","frontend":"next"}),
    )
    .unwrap();
    let preview = restore::preview(&ctx, id);
    assert_eq!(preview["warnings"].as_array().unwrap().len(), 2);
    fs::write(dir.join("bad.exe"), "ignored").unwrap();
    assert_eq!(restore::preview(&ctx, id)["ok"], false);
    for invalid in [
        "",
        "abc",
        "../20260401-151701-001-import",
        "20260401-151701-001-manual",
    ] {
        assert!(backup::load(&ctx, invalid).is_err());
        assert_eq!(restore::restore(&ctx, invalid, true)["backup"], Value::Null);
    }
}

#[cfg(unix)]
#[test]
fn linked_files_are_rejected_before_backup_and_restore() {
    use std::os::unix::fs::symlink;
    let (_temp, ctx) = profile();
    let path = ctx.root.join("outside.txt");
    fs::write(&path, b"unchanged").unwrap();
    let id = snapshot(&ctx, &["config"], &[], "auto").unwrap();
    let dir = backup::base(&ctx).unwrap().join(&id);
    symlink(&path, dir.join("list.txt")).unwrap();
    assert!(backup::load(&ctx, &id).is_err());
    symlink(&path, ctx.root.join("config.json")).unwrap();
    assert!(set_values(&ctx, &json!({"theme":"dark"})).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "unchanged");
}

#[test]
fn failed_snapshot_blocks_mutation_unchanged_actions_do_not_consume_history() {
    let (_temp, ctx) = profile();
    automatic(&ctx, &["config"], &[], || Ok(json!({}))).unwrap();
    assert_eq!(backup::list(&ctx).unwrap(), json!([]));
    fs::remove_dir(ctx.data.join("backups")).unwrap();
    fs::write(ctx.data.join("backups"), "occupied").unwrap();
    assert!(set_values(&ctx, &json!({"theme":"dark"})).is_err());
    assert!(!ctx.root.join("config.json").exists());
}

#[test]
fn verification_guards_input_and_never_replaces_a_pinned_snapshot_on_failure() {
    let (_temp, ctx) = profile();
    for bad in [
        "https://example.test",
        "loopback",
        "example.test:80",
        "127.0.0.1",
        "bad host.net",
        "",
    ] {
        assert!(verified::create(&ctx, &[bad]).is_err());
    }
    assert!(!ctx.data.exists());
    let names = vec!["example.test".to_owned()];
    let success = || vec![json!({"domain":"example.test","status":"ok"})];
    let stable = || Ok(json!({}));
    let saved = verified::verify_with(&ctx, &names, stable, |_| success()).unwrap();
    assert_eq!(saved["saved"], true);
    let marker = verified::state(&ctx);
    assert_eq!(marker["backup"], saved["backup"]);
    let failed = verified::verify_with(&ctx, &names, stable, |_| {
        vec![json!({"domain":"example.test","status":"timeout"})]
    })
    .unwrap();
    assert_eq!(failed["saved"], false);
    let changed = verified::verify_with(&ctx, &names, stable, |_| {
        atomic_write(&ctx.root.join("lists/demo.txt"), b"test\n").unwrap();
        success()
    })
    .unwrap();
    assert_eq!(changed["saved"], false);
    for _ in 0..12 {
        snapshot(&ctx, &["config"], &[], "auto").unwrap();
    }
    assert_eq!(verified::state(&ctx), marker);
    assert_eq!(backup::list(&ctx).unwrap().as_array().unwrap().len(), 11);
    let id = marker["backup"]["id"].as_str().unwrap();
    let path = ctx.data.join("backups").join(id).join("manifest.json");
    let mut raw = fs::read(&path).unwrap();
    raw.push(b' ');
    fs::write(&path, raw).unwrap();
    assert!(verified::state(&ctx)["backup"].is_null());
}

#[test]
fn full_manual_restore_and_undo_preserve_inventory_and_unknown_settings() {
    let (_temp, ctx) = profile();
    let original = ctx.root.join("lists/original.txt");
    let later = ctx.root.join("lists/later.txt");
    let content = "\u{feff}example.test\n# original\n";
    atomic_write(&original, content.as_bytes()).unwrap();
    let manual = backup::manual(&ctx).unwrap();
    let id = manual["id"].as_str().unwrap();
    fs::remove_file(&original).unwrap();
    atomic_write(&later, b"added.test\n").unwrap();
    write_json(
        &ctx.root.join("config.json"),
        &json!({"theme":"light","unknown":42}),
    )
    .unwrap();
    let preview = restore::preview(&ctx, id);
    assert_eq!(preview["ok"], true, "{preview}");
    let result = restore::restore(&ctx, id, true);
    assert_eq!(result["errors"], json!([]), "{result}");
    assert_eq!(fs::read_to_string(&original).unwrap(), content);
    assert!(!later.exists());
    let current = load(&ctx).unwrap();
    assert_eq!(current["theme"], "system");
    assert_eq!(current["unknown"], 42);
    let inverse = result["backup"].as_str().unwrap();
    assert_eq!(restore::restore(&ctx, inverse, true)["errors"], json!([]));
    assert!(!original.exists());
    assert_eq!(fs::read_to_string(later).unwrap(), "added.test\n");
    assert_eq!(load(&ctx).unwrap()["theme"], "light");
}

#[test]
fn language_and_backup_cli_render_localized_text() {
    let (_temp, mut ctx) = profile();
    for lang in ["ru", "en"] {
        ctx.lang = lang.to_owned();
        for args in [
            ["lang", "show"],
            ["lang", "catalog"],
            ["config", "verified"],
            ["config", "backups"],
        ] {
            let reply = call(&ctx, &args).unwrap();
            let text = render(&ctx, &args.map(str::to_owned), &reply);
            assert!(
                !text.is_empty() && !text.contains('{') && !text.contains("cli."),
                "{text}"
            );
        }
    }
}

#[test]
fn legacy_provider_fallback_is_profile_bound_and_cannot_override_builtin() {
    let (_temp, mut ctx) = profile();
    let user = json!([{"id":"local","name":"Local","servers":["192.0.2.1"]}]);
    write_json(&ctx.root.join("modules/dns_providers.user.json"), &user).unwrap();
    assert_eq!(
        backup::capture_state(&ctx, "dns").unwrap()[0]["id"],
        "local"
    );
    ctx.data = ctx.root.join("alternate");
    assert_eq!(backup::capture_state(&ctx, "dns").unwrap(), json!([]));
    let dir = ctx.data.join("backups/20260401-151701-001-import");
    let mut invalid = user;
    invalid[0]["id"] = json!("cloudflare");
    write_json(&dir.join("dns_providers.user.json"), &invalid).unwrap();
    assert_eq!(
        restore::preview(&ctx, "20260401-151701-001-import")["ok"],
        false
    );
}

#[test]
fn invalid_full_manifest_and_list_scope_are_rejected() {
    let (_temp, ctx) = profile();
    let manual = backup::manual(&ctx).unwrap();
    let id = manual["id"].as_str().unwrap();
    let path = ctx.data.join("backups").join(id).join("manifest.json");
    let mut doc = read_json(&path, Value::Null).unwrap();
    for flag in [json!(false), json!(1), json!("true")] {
        doc["complete_lists"] = flag;
        write_json(&path, &doc).unwrap();
        assert!(backup::load(&ctx, id).is_err());
    }
    doc["complete_lists"] = json!(true);
    doc["entries"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"../../escape.txt","exists":false}));
    write_json(&path, &doc).unwrap();
    assert!(backup::load(&ctx, id).is_err());
}

#[cfg(unix)]
#[test]
fn private_snapshots_do_not_expose_files_or_names_to_other_users() {
    use std::os::unix::fs::PermissionsExt;
    let (_temp, ctx) = profile();
    let id = snapshot(&ctx, &["telegram"], &[], "auto").unwrap();
    let dir = backup::base(&ctx).unwrap().join(id);
    for path in [&dir, &dir.join("tgproxy.json"), &dir.join("manifest.json")] {
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
}
