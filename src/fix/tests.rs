//! All tests run against an isolated model. No live probes or OS mutations.
use super::*;
use engine::{Ops, Probe, Prober};

#[derive(Default)]
struct Model {
    behavior: &'static str,
    active: String,
    changes: Vec<String>,
    events: Vec<Value>,
    restored: usize,
    cancelled: bool,
}

impl Model {
    fn check(&self, domain: &str) -> Probe {
        let id = self.active.as_str();
        let status = match (self.behavior, domain) {
            ("offline", _) => "error",
            (_, "ya.ru") if id == "break_net" => "dns",
            (_, "protected.test") if id == "unsafe" => "blocked",
            ("geo", "site.test") if id != "host1" => "denied",
            ("dns", "site.test") if id != "normal" => "dns",
            ("proxy", "site.test") if id != "proxy" => "denied",
            ("never", "site.test") => "blocked",
            ("partial", "second.test") if id != "quick" => "denied",
            ("strategy" | "cancel" | "partial", "site.test")
                if !matches!(id, "unsafe" | "break_net" | "slow" | "quick")
                    && !(self.behavior == "partial" && id == "host1") =>
            {
                "blocked"
            }
            _ => "ok",
        };
        Probe {
            status: status.into(),
            ms: Some(if id == "slow" { 150. } else { 20. }),
        }
    }
}
impl Prober for Model {
    fn batch(&self, domains: &[&str]) -> Result<Vec<Probe>> {
        Ok(domains.iter().map(|d| self.check(d)).collect())
    }
    fn checkpoint(&self) -> Result<()> {
        ensure!(!self.cancelled, "cancelled");
        Ok(())
    }
}

impl Ops for Model {
    fn progress(&mut self, event: Value) -> Result<()> {
        self.events.push(event);
        Ok(())
    }
    fn candidates(&self, step: &str, plain_dns: bool, _: &[String]) -> Result<Vec<String>> {
        let ids = match step {
            "strategy" => vec!["error", "bad", "unsafe", "break_net", "slow", "quick"],
            "hosts" => vec!["host1"],
            "dns" if plain_dns => vec!["normal", "unblock"],
            "dns" => vec!["unblock"],
            "proxy" => vec!["proxy"],
            _ => vec![],
        };
        Ok(ids.into_iter().map(str::to_owned).collect())
    }
    fn skip(&self, _: &str) -> Option<&'static str> {
        None
    }
    fn begin_step(&mut self, _: &str) -> Result<()> {
        Ok(())
    }
    fn apply(&mut self, _: &str, candidate: &str, _: &[String]) -> Result<()> {
        self.changes.push(candidate.to_owned());
        if self.behavior == "cancel" {
            self.cancelled = true;
        }
        if candidate == "error" {
            bail!("sensitive stderr")
        }
        self.active = candidate.to_owned();
        Ok(())
    }
    fn restore_step(&mut self, _: &str) -> Result<()> {
        self.active.clear();
        self.restored += 1;
        Ok(())
    }
}

fn services() -> Vec<Service> {
    vec![
        Service {
            name: "site".into(),
            targets: vec!["site.test".into()],
        },
        Service {
            name: "protected".into(),
            targets: vec!["protected.test".into()],
        },
    ]
}

fn model(behavior: &'static str) -> Model {
    Model {
        behavior,
        ..Default::default()
    }
}
fn plan() -> Plan {
    Plan {
        steps: STEPS.to_vec(),
        ..Default::default()
    }
}

#[test]
fn fast_checks_controls_and_protected_services() {
    let mut m = model("strategy");
    let report = engine::tune(&mut m, &services(), &plan()).unwrap();
    assert_eq!(
        report["fixes"]["site"],
        json!({"kind":"strategy","id":"slow"})
    );
    assert_eq!(report["services"][1]["after"]["ok"], true);
    assert_eq!(
        m.changes,
        [
            "unblock",
            "host1",
            "error",
            "bad",
            "unsafe",
            "break_net",
            "slow",
            "slow"
        ]
    );
    assert!(m.events.iter().any(|e| e["rejected"] == "canary"));
    assert!(m.events.iter().any(|e| e["rejected"] == "protected"));
    assert!(!json!(m.events).to_string().contains("sensitive"));
}

#[test]
fn smart_uses_latency_only_after_coverage() {
    let mut m = model("strategy");
    let p = Plan {
        smart: true,
        ..plan()
    };
    let result = engine::tune(&mut m, &services(), &p).unwrap();
    assert_eq!(result["fixes"]["site"]["id"], "quick");
    assert_eq!(result["after"]["services"]["site"]["ms"], 20.);
    assert_eq!(m.active, "quick");
}

#[test]
fn selection_uses_memory_then_hints_but_never_skipped_methods() {
    let mut m = model("strategy");
    let p = Plan {
        memory: json!({"site":{"kind":"strategy","id":"slow"}}),
        exclude: json!({"strategy":["slow"]}),
        hints: json!({"site":[{"kind":"strategy","id":"fake"},{"kind":"strategy","id":"quick"}]}),
        ..plan()
    };
    engine::tune(&mut m, &services(), &p).unwrap();
    assert_eq!(m.changes, ["unblock", "host1", "quick", "quick"]);
}

#[test]
fn unneeded_strategies_are_skipped_and_plain_dns_only_on_dns_failure() {
    let mut geo = model("geo");
    let report = engine::tune(&mut geo, &services(), &plan()).unwrap();
    assert_eq!(report["steps"][0]["step"], "dns");
    assert_eq!(report["steps"][1]["step"], "hosts");
    assert_eq!(report["steps"].as_array().unwrap().len(), 2);
    assert_eq!(report["fixes"]["site"]["kind"], "hosts");
    let mut dns = model("dns");
    let report = engine::tune(&mut dns, &services(), &plan()).unwrap();
    assert_eq!(report["fixes"]["site"]["id"], "normal");
    let mut proxy = model("proxy");
    let report = engine::tune(&mut proxy, &services(), &plan()).unwrap();
    assert_eq!(report["fixes"]["site"]["kind"], "proxy");
    assert!(!proxy.changes.iter().any(|s| s == "normal"));
    assert_eq!(proxy.restored, 3);
}

#[test]
fn partial_coverage_is_kept_then_improved_by_next_step() {
    let mut m = model("partial");
    let mut requested = services();
    requested[0].targets.push("second.test".into());
    let report = engine::tune(&mut m, &requested, &plan()).unwrap();
    assert_eq!(report["steps"][2]["chosen"], "quick");
    assert_eq!(report["steps"][1]["chosen"]["site"], "host1");
    assert_eq!(report["fixes"]["site"]["kind"], "strategy");
}

#[test]
fn every_failed_step_is_rolled_back_and_cancel_stops_attempts() {
    let mut failed = model("never");
    let report = engine::tune(&mut failed, &services(), &plan()).unwrap();
    assert_eq!(failed.restored, 4);
    assert_eq!(report["services"][0]["hint"], "nothing_helped");
    let mut cancelled = model("cancel");
    assert!(engine::tune(&mut cancelled, &services(), &plan()).is_err());
    assert_eq!(cancelled.changes, ["unblock"]);
}

#[test]
fn offline_or_already_healthy_never_mutate() {
    for behavior in ["ok", "offline"] {
        let mut m = model(behavior);
        let report = engine::tune(&mut m, &services(), &plan()).unwrap();
        assert_eq!(report["offline"], behavior == "offline");
        assert!(m.changes.is_empty());
    }
}

#[test]
fn cli_plan_handles_flags_and_filters_services() {
    let ctx = Context::new(PathBuf::new());
    let settings = json!({"autotune_steps":["dns","hosts"]});
    let parse_args = |args: &[&str]| {
        parse(
            &ctx,
            &args.iter().copied().map(String::from).collect::<Vec<_>>(),
            &settings,
        )
    };
    assert_eq!(parse_args(&[]).unwrap().0.steps, ["dns", "hosts"]);
    let (p, names) = parse_args(&[
        "--smart",
        "site",
        "--only=proxy,hosts",
        "--skip",
        "proxy",
        "site",
    ])
    .unwrap();
    assert!(p.smart);
    assert_eq!(p.steps, ["hosts"]);
    assert_eq!(select(&ctx, services(), &names).unwrap().len(), 1);
    assert!(select(&ctx, services(), &["missing".into()]).is_err());
    for bad in [
        &["--skip", "invalid"][..],
        &["--only=hosts", "--skip=hosts"],
        &["--only"],
    ] {
        assert!(parse_args(bad).is_err());
    }
}

#[test]
fn watch_requires_two_consecutive_failures_on_same_network() {
    let mut watch = Watch::default();
    let fail = json!({"services":[{"name":"site","ok":false}]});
    assert!(watch.due("a".into(), &fail).is_empty());
    assert!(watch.due("b".into(), &fail).is_empty());
    assert!(watch.due("b".into(), &json!({"offline":true})).is_empty());
    assert!(watch.due("b".into(), &fail).is_empty());
    assert_eq!(watch.due("b".into(), &fail), ["site"]);
}

fn record() -> Value {
    json!({"schema":1,"id":"0123456789abcdef","phase":"running","before":{
        "hosts":{"state":{"private":"must_not_share"},"block":null},
        "proxy":{"mode":"pac","lists":[],"running":false,"external":false}},
        "touched":["hosts","proxy"],"log":[]})
}

#[test]
fn interrupted_journal_rolls_back_independently_and_retries_only_failures() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Context::new(dir.path().into());
    save(&ctx, &record()).unwrap();
    let mut j = Journal::load(&ctx);
    assert_eq!(j.state()["active"]["phase"], "interrupted");
    assert!(!j.state().to_string().contains("must_not_share"));
    let mut tried = vec![];
    let result = j.rollback_with(&ctx, "reverted", |name, _| {
        tried.push(name.to_owned());
        ensure!(name != "proxy", "fake failure");
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(tried, ["proxy", "hosts"]);
    let mut j = Journal::load(&ctx);
    assert!(j.blocked());
    assert_eq!(j.active["phase"], "rollback_failed");
    j.rollback_with(&ctx, "reverted", |name, _| {
        tried.push(name.to_owned());
        Ok(())
    })
    .unwrap();
    assert_eq!(tried, ["proxy", "hosts", "proxy"]);
    assert!(j.active.is_null());
    assert_eq!(j.last["phase"], "reverted");
    assert!(!path(&ctx).exists());
}

#[test]
fn panic_or_cancellation_prevents_further_mutations() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Context::new(dir.path().into());
    let handle = journal(&ctx);
    handle.lock().active = record();
    let session = Session {
        ctx: &ctx,
        handle,
        id: "0123456789abcdef".into(),
        before: Value::Null,
        hosts_before: Value::Null,
    };
    run(&ctx, &["fix".into(), "cancel".into()]).unwrap();
    assert!(session.change(|| panic!("must not mutate")).is_err());
    abandon(&ctx).unwrap();
    assert!(!active(&ctx));
    assert!(session.change(|| panic!("must not mutate")).is_err());
    assert_eq!(journal(&ctx).lock().last["reason"], "panic");
}

#[test]
fn invalid_journal_fails_closed_except_explicit_restore() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Context::new(dir.path().into());
    save(&ctx, &json!({"unexpected":1})).unwrap();
    assert!(blocks_changes(&ctx));
    assert!(guard(&ctx, &["trial".into(), "start".into()]).is_err());
    assert!(guard(&ctx, &["config".into(), "restore".into()]).is_ok());
    assert!(recover(&ctx).is_err());
}

#[test]
fn offline_catalog_respects_user_direct_lists_and_skips_ip_only_lists() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Context::new(dir.path().into());
    let lists = ctx.root.join("lists");
    fs::create_dir(&lists).unwrap();
    crate::write_json(
        &ctx.data.join("proxy.json"),
        &json!({"direct_lists":["ignore"]}),
    )
    .unwrap();
    for (name, data) in [
        ("onlyip", "192.0.2.1"),
        ("ignore", "site.test"),
        ("russia-direct", "skip.test"),
        ("site", "www.site.test\n# comment\nsite.test"),
    ] {
        fs::write(lists.join(format!("{name}.txt")), data).unwrap();
    }
    let report = run(&ctx, &["fix".into(), "services".into()]).unwrap();
    assert_eq!(report, json!([{"name":"site","targets":["site.test"]}]));
}

#[test]
fn human_output_translates_reasons_and_shows_current_candidate_without_raw_json() {
    let mut ctx = Context::new(PathBuf::new());
    let mut result =
        json!({"services":[{"name":"site","ok":false,"reasons":["dpi"],"covered":1,"total":3}]});
    assert_eq!(
        render(&ctx, "check", &result),
        "site: не открывается (блокировка DPI), открылось адресов: 1 из 3"
    );
    result = json!({"active":{"phase":"running","current":{"step":"strategy","candidate":"quick","index":1,"total":5}}});
    assert!(render(&ctx, "status", &result).contains("quick — 2 из 5"));
    ctx.lang = "en".into();
    let text = render(&ctx, "status", &result);
    assert!(text.contains("quick") && !text.contains('{'));
}

#[test]
fn legacy_start_validates_before_creating_a_worker_or_touching_system() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Context::new(dir.path().into());
    assert!(
        start_background(&ctx, &["fix".into(), "run".into(), "--only=invalid".into()]).is_err()
    );
    assert!(start_background(&ctx, &["fix".into(), "check".into()]).is_err());
    assert!(!active(&ctx));
    assert!(!path(&ctx).exists());
}

#[test]
fn completed_session_can_be_kept_after_restart_without_exposing_its_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Context::new(dir.path().into());
    let mut done = record();
    done["phase"] = json!("done");
    done["report"] = json!({"services":[]});
    save(&ctx, &done).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(path(&ctx)).unwrap().permissions().mode() & 0o077,
            0
        );
    }
    assert!(active(&ctx));
    assert!(!blocks_changes(&ctx));
    let state = run(&ctx, &["fix".into(), "keep".into()]).unwrap();
    assert!(state["active"].is_null());
    assert_eq!(state["last"]["phase"], "kept");
    assert!(!state.to_string().contains("must_not_share"));
    assert!(!path(&ctx).exists());
}

#[test]
fn benchmark_includes_healthy_services_and_restores_without_applying_a_winner() -> Result<()> {
    let ctx = Context::new(PathBuf::new());
    let (plan, _) = parse(
        &ctx,
        &["site".into(), "--test-strategies".into()],
        &json!({}),
    )?;
    assert!(parse(&ctx, &["--test-strategies".into()], &json!({})).is_err());
    let mut m = model("ok");
    let report = engine::tune(&mut m, &services()[..1], &plan)?;
    assert_eq!(report["benchmark"], true);
    assert_eq!(
        m.changes,
        ["error", "bad", "unsafe", "break_net", "slow", "quick"]
    );
    assert_eq!(m.restored, 1);
    assert!(m.active.is_empty());
    assert_eq!(report["fixes"], json!({}));
    Ok(())
}
