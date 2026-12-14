use super::*;

fn fixture() -> (tempfile::TempDir, Context) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Context::new(dir.path().to_owned());
    (dir, ctx)
}

fn call(ctx: &Context, args: &[&str]) -> Result<Value> {
    let args: Vec<_> = std::iter::once("lists")
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect();
    run(ctx, &args)
}

#[test]
fn offline_show_and_merge_preserve_input_order_and_comments() -> Result<()> {
    let (_dir, ctx) = fixture();
    assert_eq!(
        run_offline(&ctx, &["lists".into(), "show".into()])?,
        json!([])
    );
    assert!(!ctx.root.join("lists").exists());
    assert!(!ctx.data.exists());
    fs::create_dir(ctx.root.join("lists"))?;
    fs::write(
        path(&ctx, "b")?,
        "# comment\r\nOne.com   # first\r\n\r\n1.2.3.4\r\n",
    )?;
    fs::write(path(&ctx, "a")?, "1.2.3.4\ntwo.org\n")?;
    assert_eq!(
        run_offline(&ctx, &["lists".into(), "show".into()])?,
        json!([{"name":"a","count":2},{"name":"b","count":2}])
    );
    assert_eq!(
        call(&ctx, &["show", "b"])?["content"],
        "# comment\nOne.com   # first\n\n1.2.3.4\n"
    );
    assert_eq!(
        list_index(&ctx)?[1]["entries"],
        json!(["One.com", "1.2.3.4"])
    );
    assert_eq!(
        load_lists(&ctx, &["b".into(), "a".into()])?,
        ["One.com", "1.2.3.4", "two.org"]
    );
    let (domains, networks) = split_lists(&ctx, &["b".into(), "a".into()])?;
    assert_eq!(domains, ["one.com", "two.org"]);
    assert_eq!(networks, ["1.2.3.4/32"]);
    Ok(())
}

#[test]
fn lifecycle_and_conflicts() -> Result<()> {
    let (dir, ctx) = fixture();
    let name = "my-list_v2.final";
    assert_eq!(
        call(&ctx, &["create", name])?,
        json!({"name":name,"count":0})
    );
    assert!(call(&ctx, &["create", name]).is_err());
    let original = read_raw(&ctx, name)?;
    assert_eq!(original, "# my-list_v2.final\n");
    let source = dir.path().join("input");
    fs::write(&source, "test.org\r\nsub.test.org\r\n\r\n")?;
    let hash = content_hash(original.as_bytes());
    let command = [
        "save",
        name,
        "--file",
        source.to_str().unwrap(),
        "--if-hash",
        &hash,
    ];
    assert_eq!(call(&ctx, &command)?["count"], 2);
    assert_eq!(
        fs::read_to_string(path(&ctx, name)?)?,
        "test.org\nsub.test.org\n"
    );
    fs::write(&source, "conflict")?;
    assert!(call(&ctx, &command).is_err());
    assert!(save_checked(&ctx, name, "conflict", &original).is_err());
    assert_eq!(read_raw(&ctx, name)?, "test.org\nsub.test.org\n");
    assert!(call(&ctx, &["rename", "missing", name]).is_err());
    call(&ctx, &["create", "preserve"])?;
    assert!(call(&ctx, &["rename", name, "preserve"]).is_err());
    assert_eq!(read_raw(&ctx, "preserve")?, "# preserve\n");
    call(&ctx, &["rename", name, name])?;
    assert_eq!(call(&ctx, &["rename", name, "new"])?["count"], 2);
    assert!(!path(&ctx, name)?.exists());
    call(&ctx, &["delete", "new"])?;
    call(&ctx, &["delete", "new"])?;
    assert!(!path(&ctx, "new")?.exists());
    Ok(())
}

#[test]
fn add_and_remove_deduplicate_without_rewriting_unrelated_lines() -> Result<()> {
    let (_dir, ctx) = fixture();
    let added = call(
        &ctx,
        &["add", "svc", "One.ru", "one.ru", "two.ru", "two.ru"],
    )?;
    assert_eq!(added["added"], json!(["One.ru", "two.ru"]));
    assert_eq!(added["skipped"], json!(["one.ru", "two.ru"]));
    assert_eq!(read_raw(&ctx, "svc")?, "# svc\nOne.ru\ntwo.ru\n");
    save_raw(&ctx, "svc", "# top\none.ru  # remove\n\n  two.ru # keep\n")?;
    assert_eq!(
        call(&ctx, &["remove", "svc", "ONE.ru"])?["removed"],
        json!(["one.ru"])
    );
    assert_eq!(read_raw(&ctx, "svc")?, "# top\n\n  two.ru # keep\n");
    Ok(())
}

#[test]
fn validation_handles_invalid_filenames_and_encodings_individually() -> Result<()> {
    let (_dir, ctx) = fixture();
    fs::create_dir(ctx.root.join("lists"))?;
    fs::write(ctx.root.join("lists/bad name.txt"), "test.org")?;
    fs::write(path(&ctx, "cp1251")?, b"\xfe\xff")?;
    fs::write(path(&ctx, "good")?, "test.org\n")?;
    let all = call(&ctx, &["validate"])?;
    assert_eq!(all["lists"][0]["name"], "bad name");
    assert_eq!(all["lists"][0]["ok"], false);
    assert_eq!(all["lists"][1]["ok"], false);
    assert_eq!(all["lists"][2]["ok"], true);
    assert!(call(&ctx, &["validate", "missing"]).is_err());
    assert!(call(&ctx, &["apply", "missing"]).is_err());
    assert_eq!(
        call(&ctx, &["apply", "good"])?,
        json!({"applied":["good"],"modules":[],"apply_errors":[]})
    );
    Ok(())
}

#[test]
fn paths_cannot_escape_list_directory_or_target_windows_devices() {
    let (_dir, ctx) = fixture();
    for name in [
        "", " ", "..", "../x", "a/b", "a\\b", "a b", "a:", "con", "nul.more", "LPT9", "COM1",
    ] {
        assert!(path(&ctx, name).is_err(), "{name:?}");
        assert!(load_list(&ctx, name).is_err());
    }
}

#[cfg(unix)]
#[test]
fn symbolic_links_are_rejected() -> Result<()> {
    use std::os::unix::fs::symlink;
    let (dir, ctx) = fixture();
    let external = dir.path().join("outside");
    fs::write(&external, "protected")?;
    fs::create_dir(ctx.root.join("lists"))?;
    symlink(&external, path(&ctx, "target")?)?;
    assert!(save_raw(&ctx, "target", "no").is_err());
    assert!(read_raw(&ctx, "target").is_err());
    assert!(call(&ctx, &["delete", "target"]).is_err());
    assert_eq!(fs::read_to_string(&external)?, "protected");
    fs::rename(ctx.root.join("lists"), ctx.root.join("real"))?;
    symlink(ctx.root.join("real"), ctx.root.join("lists"))?;
    assert!(path(&ctx, "new").is_err());
    Ok(())
}

#[test]
fn watcher_settles_and_deduplicates_crlf_and_own_writes() -> Result<()> {
    let (_dir, ctx) = fixture();
    let mut watcher = Watcher::new(&ctx)?;
    assert!(!ctx.data.exists());
    let log = ctx.data.join("changes.log");
    save_raw(&ctx, "svc", "first.org\n")?;
    watcher.poll(&ctx)?;
    watcher.poll(&ctx)?;
    fs::write(path(&ctx, "svc")?, "first.org\r\n")?;
    watcher.poll(&ctx)?;
    watcher.poll(&ctx)?;
    assert!(!log.exists());
    fs::write(path(&ctx, "svc")?, "one.org\n")?;
    watcher.poll(&ctx)?;
    fs::write(path(&ctx, "svc")?, "one.org\ntwo.org\n")?;
    watcher.poll(&ctx)?;
    assert!(!log.exists());
    watcher.poll(&ctx)?;
    watcher.poll(&ctx)?;
    assert!(fs::read_to_string(&log)?.ends_with("\tfile\tlists edit svc\tok\n"));
    fs::remove_file(path(&ctx, "svc")?)?;
    watcher.poll(&ctx)?;
    watcher.poll(&ctx)?;
    fs::write(path(&ctx, "svc")?, "one.org\ntwo.org\n")?;
    watcher.poll(&ctx)?;
    watcher.poll(&ctx)?;
    let saved = fs::read_to_string(log)?;
    assert_eq!(saved.lines().count(), 3);
    assert!(saved.contains("\tfile\tlists delete svc\tok\n"));
    assert!(saved.ends_with("\tfile\tlists create svc\tok\n"));
    Ok(())
}

#[test]
fn watcher_reapplies_an_external_revert_before_next_poll() -> Result<()> {
    let (_dir, ctx) = fixture();
    fs::create_dir(ctx.root.join("lists"))?;
    let file = path(&ctx, "svc")?;
    fs::write(&file, b"a.org\n")?;
    let mut watcher = Watcher::new(&ctx)?;
    save_raw(&ctx, "svc", "different.org")?;
    // The disk has the old content but the active rules use the newer value.
    fs::write(file, b"a.org\r\n")?;
    watcher.poll(&ctx)?;
    watcher.poll(&ctx)?;
    assert!(
        fs::read_to_string(ctx.data.join("changes.log"))?.ends_with("\tfile\tlists edit svc\tok\n")
    );
    Ok(())
}

#[test]
fn save_validation_errors_do_not_block_later_fixes() -> Result<()> {
    let (_dir, ctx) = fixture();
    save_raw(&ctx, "svc", "has space.org\n")?;
    assert_eq!(validate_list(&ctx, "svc")?["ok"], false);
    save_raw(&ctx, "svc", "now-valid.org\n")?;
    assert_eq!(validate_list(&ctx, "svc")?["ok"], true);
    Ok(())
}

#[test]
fn cli_renders_localized_counts_and_validation_locations() -> Result<()> {
    let (_dir, mut ctx) = fixture();
    let args = ["lists", "add", "test", "example.org", "Example.org"].map(String::from);
    let data = run(&ctx, &args)?;
    assert_eq!(render(&ctx, &args, &data), "Добавлено: 1 (уже были: 1)");
    save_raw(&ctx, "test", "a.org\nbad..org\n")?;
    let args = ["lists", "validate", "test"].map(String::from);
    let report = render(&ctx, &args, &run(&ctx, &args)?);
    assert!(report.contains("строка 2"));
    assert!(report.contains("ошибок 1"));
    ctx.lang = "en".into();
    let report = render(&ctx, &args, &run(&ctx, &args)?);
    assert!(report.contains("line 2"));
    assert!(report.contains("1 error, 2 entries"));
    Ok(())
}

#[test]
fn offline_edits_never_refresh_live_consumers() -> Result<()> {
    let (_dir, ctx) = fixture();
    fs::create_dir(&ctx.data)?;
    fs::write(ctx.data.join("proxy.json"), b"invalid")?;
    let args = ["lists", "add", "test", "a.org"].map(String::from);
    let result = run_offline(&ctx, &args)?;
    assert_eq!(
        result,
        json!({"name":"test","added":["a.org"],"skipped":[]})
    );
    assert!(run_offline(&ctx, &["lists".into(), "apply".into()]).is_err());
    let saved = save_raw(&ctx, "test", "b.org\n")?;
    assert_eq!(saved["apply_errors"][0]["module"], "proxy");
    assert_eq!(read_raw(&ctx, "test")?, "b.org\n");
    Ok(())
}

#[test]
fn online_show_marks_active_assignments() -> Result<()> {
    let (_dir, ctx) = fixture();
    fs::create_dir(&ctx.data)?;
    fs::create_dir(ctx.root.join("lists"))?;
    fs::write(path(&ctx, "site")?, "site.org\n")?;
    fs::write(ctx.data.join("winws.json"), r#"{"lists":["site"]}"#)?;
    fs::write(ctx.data.join("proxy.json"), r#"{"lists":["other"]}"#)?;
    fs::write(
        ctx.data.join("hosts.json"),
        r#"{"assignments":{"static":true,"provider":["site"]}}"#,
    )?;
    let result = call(&ctx, &["show"])?;
    assert_eq!(
        result,
        json!([{"name":"site","count":1,"proxy":false,"hosts":true,"winws":true}])
    );
    Ok(())
}

#[test]
fn concurrent_edits_merge_and_only_one_guarded_save_can_win() -> Result<()> {
    let (_dir, ctx) = fixture();
    let workers: Vec<_> = (0..5)
        .map(|i| {
            let ctx = ctx.clone();
            std::thread::spawn(move || call(&ctx, &["add", "sites", &format!("site{i}.org")]))
        })
        .collect();
    for job in workers {
        job.join().unwrap()?;
    }
    assert_eq!(load_list(&ctx, "sites")?.len(), 5);
    let original = read_raw(&ctx, "sites")?;
    let saves = ["one.org", "two.org"].map(|contents| {
        let ctx = ctx.clone();
        let base = original.clone();
        std::thread::spawn(move || save_checked(&ctx, "sites", contents, &base))
    });
    let accepted = saves.map(|job| job.join().unwrap().is_ok());
    assert_ne!(accepted[0], accepted[1]);
    let expected = if accepted[0] {
        "one.org\n"
    } else {
        "two.org\n"
    };
    assert_eq!(read_raw(&ctx, "sites")?, expected);
    Ok(())
}

#[test]
fn import_cannot_overwrite_a_list_created_after_the_preview() -> Result<()> {
    let (_dir, ctx) = fixture();
    save_new(&ctx, "fresh", "first.org")?;
    assert!(save_new(&ctx, "fresh", "overwrite.org").is_err());
    assert!(save_raw(&ctx, "fresh", "bad\0text").is_err());
    assert_eq!(read_raw(&ctx, "fresh")?, "first.org\n");
    Ok(())
}

#[test]
fn catalog_matches_spaced_names_and_aliases_offline() -> Result<()> {
    let (_dir, ctx) = fixture();
    for (query, name) in [
        ("YouTube   Music", "youtube"),
        ("Ютуб Мьюзик", "youtube"),
        ("СТИМ", "steam"),
        ("Apple Music", "apple-music"),
        ("Google Gemini", "google-gemini"),
        ("Chat GPT", "openai"),
        ("Тик Ток", "tiktok"),
        ("X", "x"),
    ] {
        let found = call(&ctx, &["find", query])?;
        assert_eq!(found[0]["name"], name, "{query}");
    }
    assert!(ctx.root.read_dir()?.next().is_none());
    save_raw(&ctx, "chatgpt", "local.example\n")?;
    let found = call(&ctx, &["find", "ChatGPT"])?;
    assert_eq!(found[0]["name"], "chatgpt");
    assert_eq!(found[0]["local"], true);
    assert_eq!(found[1]["name"], "openai");
    Ok(())
}

#[test]
fn domain_search_matches_real_suffixes_and_prefers_specialized_lists() -> Result<()> {
    let (_dir, ctx) = fixture();
    for (query, name) in [
        ("https://music.YOUTUBE.com:443/watch?v=42", "youtube"),
        ("store.steampowered.com/path", "steam"),
        ("https://a:b@web.whatsapp.com/#private", "whatsapp"),
        ("//discord.com.", "discord"),
        ("chatgpt.com:443", "openai"),
    ] {
        let found = call(&ctx, &["find", query])?;
        assert_eq!(found[0]["name"], name, "{query}");
        assert!(!found.to_string().contains("private"));
    }
    for query in [
        "notwhatsapp.com",
        "notyoutube.com",
        "youtube.com.example.org",
        "https://example.invalid/youtube.com",
        "file:///etc/hosts",
        "https://",
    ] {
        assert_eq!(call(&ctx, &["find", query])?, json!([]), "{query}");
    }
    save_raw(&ctx, "whatsapp", "other.example\n")?;
    let found = call(&ctx, &["find", "web.whatsapp.com"])?;
    assert!(found[0].get("local").is_none());
    save_raw(&ctx, "whatsapp", "whatsapp.com\n")?;
    let found = call(&ctx, &["find", "web.whatsapp.com"])?;
    assert_eq!(found[0]["local"], true);
    Ok(())
}

#[test]
fn text_summary_preserves_complete_json_and_avoids_file_replacement() -> Result<()> {
    let (_dir, mut ctx) = fixture();
    let args = ["lists", "find", "apple"].map(String::from);
    let data = run(&ctx, &args)?;
    assert!(data[0]["domains"].as_array().unwrap().len() > 1000);
    for lang in ["ru", "en"] {
        ctx.lang = lang.into();
        let summary = render(&ctx, &args, &data);
        assert!(summary.lines().count() <= 15);
        assert!(summary.lines().all(|line| line.chars().count() <= 60));
        assert!(summary.contains("apple  ·  v2fly"));
        assert!(summary.contains("chimera lists import-service apple"));
        assert!(summary.contains("--json"));
        let empty = render(&ctx, &args, &json!([]));
        assert!(empty.contains(if lang == "ru" {
            "Совпадений нет"
        } else {
            "No matching services"
        }));
    }
    save_raw(&ctx, "apple", "apple.com\n192.0.2.0/24\n")?;
    let data = run(&ctx, &args)?;
    let summary = render(&ctx, &args, &data);
    assert!(summary.contains("1 domain"));
    assert!(summary.contains("1 subnet"));
    assert!(summary.contains("chimera lists show apple"));
    assert!(!summary.contains("import-service"));
    assert_eq!(data[0]["networks"], json!(["192.0.2.0/24"]));
    Ok(())
}

#[test]
fn cli_search_previews_queried_host_without_printing_url_secrets() -> Result<()> {
    let (_dir, ctx) = fixture();
    let args = [
        "lists",
        "find",
        "https://u:PRIVATE@store.steampowered.com:443/a?secret=PRIVATE",
    ]
    .map(String::from);
    let summary = render(&ctx, &args, &run(&ctx, &args)?);
    assert!(
        summary
            .lines()
            .nth(1)
            .unwrap()
            .trim_start()
            .starts_with("steampowered.com")
    );
    assert!(!summary.contains("PRIVATE"));
    let args = ["lists", "find", "Ватсап"].map(String::from);
    let summary = render(&ctx, &args, &run(&ctx, &args)?);
    assert!(summary.contains("whatsapp.com"));
    assert!(summary.contains("whatsapp.net"));
    Ok(())
}
