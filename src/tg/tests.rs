use super::*;

fn invoke(ctx: &Context, args: &[&str]) -> Result<Value> {
    let cmd = std::iter::once("tg")
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    run(ctx, &cmd)
}

#[test]
fn state_is_read_only_and_backwards_compatible() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let ctx = Context::new(tmp.path().to_owned());
    let state = invoke(&ctx, &["state"])?;
    assert!(!ctx.data.exists());
    assert_eq!(state["host"], "127.0.0.1");
    assert_eq!(state["port"], 1443);
    assert_eq!(
        state["dc_redirects"],
        json!({"2":"149.154.167.220","4":"149.154.167.220"})
    );
    assert_eq!(state["cfproxy_h2_media"], true);
    assert_eq!(state["running"], false);
    assert_eq!(invoke(&ctx, &["stats"])?["up"], "0.0B");
    let old = json!({"host":"localhost","port":999,"autostart":false,"secret":"AA".repeat(16)});
    write_json(&ctx.root.join("modules/tgproxy/state.json"), &old)?;
    autostart(&ctx)?;
    let legacy = invoke(&ctx, &["state"])?;
    assert_eq!(legacy["host"], "localhost");
    assert_eq!(legacy["port"], 999);
    assert_eq!(legacy["cfproxy_h2_media"], true);
    assert!(!ctx.data.exists());
    assert!(legacy["secret"].is_null() && legacy["link"].is_null());
    let link = invoke(&ctx, &["link"])?;
    assert!(
        link["link"]
            .as_str()
            .unwrap()
            .ends_with(&format!("dd{}", "aa".repeat(16)))
    );
    assert!(ctx.data.join("tgproxy.json").exists());
    Ok(())
}

#[test]
fn link_matches_secret_and_regen_changes_it() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut ctx = Context::new(tmp.path().to_owned());
    let secret = "ab".repeat(16);
    invoke(
        &ctx,
        &[
            "config",
            "--port=00999",
            "--secret",
            &format!("ee{secret}"),
            "--autostart",
            "on",
        ],
    )?;
    let link = invoke(&ctx, &["link"])?;
    assert!(link["link"] == format!("tg://proxy?server=127.0.0.1&port=999&secret=dd{secret}"));
    let v = invoke(
        &ctx,
        &[
            "advanced",
            "fake_tls_domain=Example.Com",
            "cfproxy_h2_media=off",
            "cfproxy_worker_domains=one.co, Two.co;ONE.CO",
            "dc_redirects={\"4\":\"1.1.1.1\"}",
        ],
    )?;
    assert_eq!(v["autostart"], true);
    assert_eq!(v["cfproxy_h2_media"], false);
    assert_eq!(v["cfproxy_worker_domains"], json!(["one.co", "two.co"]));
    assert_eq!(v["dc_redirects"], json!({"4":"1.1.1.1"}));
    assert!(v["secret"].is_null() && v["link"].is_null());
    ctx.show_secrets = true;
    let state = invoke(&ctx, &["state"])?;
    assert!(
        state["link"]
            .as_str()
            .unwrap()
            .ends_with(&format!("ee{secret}6578616d706c652e636f6d"))
    );
    let rotated = invoke(&ctx, &["regen-secret"])?;
    assert!(rotated["secret"] != state["secret"]);
    assert_eq!(rotated["secret"].as_str().unwrap().len(), 32);
    let restored = restore(&ctx, &state)?;
    assert!(restored["link"] == state["link"]);
    assert!(invoke(&ctx, &["advanced", "fake_tls_domain="])?["link"] == link["link"]);
    Ok(())
}

#[test]
fn invalid_options_never_mutate_config() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let ctx = Context::new(tmp.path().to_owned());
    invoke(&ctx, &["config", "--autostart", "off"])?;
    let path = ctx.data.join("tgproxy.json");
    let before = std::fs::read(&path)?;
    for args in [
        &["config", "--port", "0"][..],
        &["config", "--port", "65536"],
        &["config", "--port", "1.5"],
        &["config", "--host", "localhost&x=1"],
        &["config", "--secret", "invalid"],
        &["config", "--autostart", "garbage"],
        &["advanced", "oops"],
        &["advanced", "unknown=true"],
        &[
            "advanced",
            "cfproxy_h2_media=false",
            "fake_tls_domain=bad..co",
        ],
        &["advanced", "dc_redirects=[]"],
        &["advanced", "dc_redirects={\"x\":\"1.1.1.1\"}"],
        &["advanced", "dc_redirects={\"2\":\"bad\"}"],
        &["advanced", "cfproxy_worker_domains=a.example,-bad.com"],
        &["advanced", "cfproxy_user_domains=[1]"],
    ] {
        assert!(invoke(&ctx, args).is_err(), "accepted {args:?}");
    }
    assert!(std::fs::read(path)? == before);
    Ok(())
}

#[test]
fn domain_validation_and_counters() {
    for d in [
        "",
        "localhost",
        "-bad.com",
        "bad-.com",
        "bad..com",
        ".com",
        "example.",
        "exa mple.com",
        "example.c",
        "under_score.com",
        "example.123",
    ] {
        assert!(domain(d).is_none());
    }
    assert_eq!(domain("exAmPle.Com"), Some("example.com".into()));
    assert_eq!(domain("пример.рф"), Some("xn--e1afmkfd.xn--p1ai".into()));
    let stats = Stats::default();
    stats.up.store(2048, Relaxed);
    stats.down.store(3 << 20, Relaxed);
    stats.h2.store(7, Relaxed);
    assert_eq!(stats.report()["h2"], 7);
    assert_eq!(stats.report()["up"], "2.0KB");
    assert_eq!(stats.report()["down"], "3.0MB");
}

#[test]
fn failed_restart_rolls_back_running_instance_and_disk() -> Result<()> {
    fn start(_ctx: &Context, cfg: &Config) -> Result<Worker> {
        ensure!(cfg.port != 1234, "mock port occupied");
        let (stop, rx) = oneshot::channel();
        let thread = thread::spawn(move || {
            let _ = rx.blocking_recv();
        });
        Ok(Worker {
            stop,
            thread,
            config: cfg.clone(),
            stats: Arc::default(),
        })
    }
    let tmp = tempfile::tempdir()?;
    let ctx = Context::new(tmp.path().to_owned());
    let mut workers = HashMap::new();
    let cfg = replace(&ctx, &mut workers, Config::default(), start)?;
    workers.insert(ctx.data.clone(), start(&ctx, &cfg)?);
    let mut changed = cfg.clone();
    changed.port = 1234;
    assert!(replace(&ctx, &mut workers, changed.clone(), start).is_err());
    assert!(load(&ctx)? == cfg);
    assert!(workers[&ctx.data].config == cfg);
    assert!(!workers[&ctx.data].thread.is_finished());
    changed.port = 2345;
    replace(&ctx, &mut workers, changed.clone(), start)?;
    assert!(load(&ctx)? == changed);
    assert!(workers[&ctx.data].config == changed);
    workers.remove(&ctx.data).unwrap().stop()?;
    Ok(())
}

#[test]
fn isolated_data_profile_never_imports_legacy_secrets() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut ctx = Context::new(tmp.path().to_owned());
    let old = json!({"host":"localhost","port":999,"autostart":false,"secret":"AA".repeat(16)});
    write_json(&ctx.root.join("modules/tgproxy/state.json"), &old)?;
    ctx.data = ctx.root.join("test-profile");
    ctx.show_secrets = true;
    let state = invoke(&ctx, &["state"])?;
    assert_eq!(state["port"], 1443);
    assert!(state["secret"].is_null());
    assert!(state["link"].is_null());
    assert!(!ctx.data.exists());
    Ok(())
}
