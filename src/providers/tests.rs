use super::*;
use tempfile::{TempDir, tempdir};

fn fixture() -> (TempDir, Context) {
    let dir = tempdir().unwrap();
    let ctx = Context::new(dir.path().to_owned());
    (dir, ctx)
}

fn call(ctx: &Context, args: &[&str]) -> Result<Value> {
    run(ctx, &args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

#[test]
fn registry_contains_shipped_and_user_providers_and_counts_bindings() -> Result<()> {
    let (_dir, ctx) = fixture();
    write_json(
        &ctx.data.join("hosts.json"),
        &json!({"enabled":false,"assignments":{"comss":["a","b"],"flowseal-hosts":true}}),
    )?;
    let p = call(
        &ctx,
        &[
            "providers",
            "add",
            "Home",
            "--doh",
            "https://dns.example/query",
            "--unblock",
        ],
    )?;
    assert_eq!(p["id"], "home");
    assert_eq!(p["unblock"], true);
    let list = call(&ctx, &["providers", "list"])?;
    let find = |id: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .unwrap()
    };
    assert_eq!(find("flowseal-hosts")["kind"], "static");
    assert_eq!(find("flowseal-hosts")["hosts_lists"], 1);
    assert_eq!(find("comss")["kind"], "dns");
    assert_eq!(find("comss")["hosts_lists"], 2);
    assert_eq!(find("home")["builtin"], false);
    assert_eq!(find("home")["hosts_lists"], 0);
    assert!(!visible_dns(&ctx)?.iter().any(|p| p["id"] == "home"));
    assert!(call(&ctx, &["providers", "hide", "comss"]).is_err());
    assert!(call(&ctx, &["providers", "hide", "flowseal-hosts"]).is_err());
    assert!(call(&ctx, &["providers", "hide", "home"]).is_err());
    assert!(!ctx.root.join("config.json").exists());
    Ok(())
}

#[test]
fn hiding_preserves_lookup_and_is_reversible() -> Result<()> {
    let (_dir, ctx) = fixture();
    assert_eq!(
        call(&ctx, &["providers", "hide", "google"])?,
        json!(["google"])
    );
    assert_eq!(
        call(&ctx, &["providers", "hide", "cloudflare", "on"])?,
        json!(["cloudflare", "google"])
    );
    assert!(!visible_dns(&ctx)?.iter().any(|p| p["id"] == "google"));
    assert_eq!(get(&ctx, "google")?["builtin"], true);
    assert!(
        listing(&ctx)?
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "google" && p["hidden"] == true)
    );
    assert_eq!(
        call(&ctx, &["providers", "hide", "google", "false"])?,
        json!(["cloudflare"])
    );
    assert!(visible_dns(&ctx)?.iter().any(|p| p["id"] == "google"));
    Ok(())
}

#[test]
fn edits_keep_ids_and_aliases_use_the_same_store() -> Result<()> {
    let (_dir, ctx) = fixture();
    let dns = call(
        &ctx,
        &[
            "dns",
            "provider-add",
            " New server ",
            "192.0.2.1",
            "192.0.2.2",
            "--ipv6",
            "2001:db8::1, 2001:db8::2;2001:db8::3",
            "--dot=DNS.Example",
            "--filtering",
        ],
    )?;
    assert_eq!(
        dns,
        json!({"name":"New server","id":"new-server","doh":"","dot":"dns.example",
        "servers":["192.0.2.1","192.0.2.2"],"ipv6":["2001:db8::1","2001:db8::2","2001:db8::3"],"filter":true,"unblock":false})
    );
    let copy = call(
        &ctx,
        &[
            "hosts",
            "provider-add",
            "new server",
            "https://dns.example/query",
            "192.0.2.10",
        ],
    )?;
    assert_eq!(copy["id"], "new-server-2");
    assert_eq!(copy["unblock"], true);
    let updated = call(
        &ctx,
        &[
            "providers",
            "edit",
            "new-server",
            "Changed",
            "--ipv6",
            "2001:db8::1",
        ],
    )?;
    assert_eq!(updated["id"], "new-server");
    assert_eq!(updated["name"], "Changed");
    assert_eq!(updated["filter"], false);
    assert!(visible_dns(&ctx)?.iter().any(|p| p["id"] == "new-server"));
    assert_eq!(
        call(&ctx, &["dns", "provider-delete", "new-server"])?,
        Value::Null
    );
    assert!(get(&ctx, "new-server").is_err());
    call(&ctx, &["providers", "delete", "new-server-2"])?;
    assert_eq!(users(&ctx, false)?, Vec::<Value>::new());
    Ok(())
}

#[test]
fn reserved_ids_are_never_reused_or_mutated() -> Result<()> {
    let (_dir, ctx) = fixture();
    for (name, id) in [
        ("Cloudflare", "cloudflare-2"),
        ("Flowseal hosts", "flowseal-hosts-2"),
        ("Дома", "dns"),
        ("Школа", "dns-2"),
    ] {
        assert_eq!(
            call(&ctx, &["providers", "add", name, "192.0.2.1"])?["id"],
            id
        );
    }
    let before = users(&ctx, false)?;
    assert!(
        call(
            &ctx,
            &["providers", "edit", "cloudflare", "Other", "192.0.2.2"]
        )
        .is_err()
    );
    assert!(call(&ctx, &["providers", "delete", "flowseal-hosts"]).is_err());
    assert!(call(&ctx, &["providers", "delete", "google"]).is_err());
    assert_eq!(users(&ctx, false)?, before);
    Ok(())
}

#[test]
fn malformed_records_are_ignored_on_read_and_preserved_on_disk() -> Result<()> {
    let (_dir, ctx) = fixture();
    let path = ctx.data.join(USERS);
    let data = json!([null, {}, 10, {"id":"custom","servers":["192.0.2.2"]},{"id":"google","builtin":false}]);
    write_json(&path, &data)?;
    assert_eq!(get(&ctx, "custom")?["builtin"], false);
    assert_eq!(get(&ctx, "google")?["builtin"], true);
    assert!(call(&ctx, &["providers", "add", "My DNS", "192.0.2.1"]).is_err());
    assert_eq!(read_json(&path, Value::Null)?, data);
    std::fs::write(&path, "{")?;
    assert!(get(&ctx, "cloudflare").is_ok());
    assert!(call(&ctx, &["providers", "add", "My DNS", "192.0.2.1"]).is_err());
    assert_eq!(std::fs::read_to_string(path)?, "{");
    Ok(())
}

#[test]
fn private_endpoints_round_trip_without_disclosing_queries() -> Result<()> {
    let (_dir, mut ctx) = fixture();
    let private = "https://dns.example/query?profile=private#note";
    let public = "https://dns.example/query";
    let added = call(&ctx, &["providers", "add", "Home", "--doh", private])?;
    assert_eq!(added["doh"], public);
    assert!(!listing(&ctx)?.to_string().contains("private"));
    call(
        &ctx,
        &["providers", "edit", "home", "Renamed", "--doh", public],
    )?;
    assert_eq!(get(&ctx, "home")?["doh"], private);
    ctx.show_secrets = true;
    assert!(listing(&ctx)?.to_string().contains(private));
    call(
        &ctx,
        &["providers", "edit", "home", "Renamed", "--doh", public],
    )?;
    assert_eq!(get(&ctx, "home")?["doh"], public);
    Ok(())
}

#[test]
fn legacy_data_is_read_only_until_first_save_and_isolated() -> Result<()> {
    let (_dir, mut ctx) = fixture();
    let legacy = ctx.root.join("modules").join(USERS);
    let data = json!([{"id":"my","name":"My","servers":["192.0.2.1"]}]);
    write_json(&legacy, &data)?;
    assert_eq!(get(&ctx, "my")?["name"], "My");
    assert!(!ctx.data.join(USERS).exists());
    call(&ctx, &["providers", "add", "Another", "192.0.2.2"])?;
    assert_eq!(users(&ctx, false)?.len(), 2);
    assert_eq!(read_json(&legacy, Value::Null)?, data);
    ctx.data = ctx.root.join("isolated");
    assert!(users(&ctx, false)?.is_empty());
    Ok(())
}

#[test]
fn concurrent_adds_allocate_independent_ids() -> Result<()> {
    let (_dir, ctx) = fixture();
    std::thread::scope(|s| {
        for _ in 0..5 {
            s.spawn(|| call(&ctx, &["providers", "add", "Home", "192.0.2.1"]).unwrap());
        }
    });
    let saved = users(&ctx, false)?;
    assert_eq!(saved.len(), 5);
    assert_eq!(saved[4]["id"], "home-5");
    Ok(())
}

#[test]
fn failed_hosts_update_restores_unchanged_dns_file() -> Result<()> {
    let (_dir, ctx) = fixture();
    call(
        &ctx,
        &["providers", "add", "Home", "192.0.2.1", "--unblock"],
    )?;
    let path = ctx.data.join(USERS);
    let before = std::fs::read(&path)?;
    std::fs::write(ctx.data.join("hosts.json"), "{")?;
    assert!(call(&ctx, &["providers", "edit", "home", "Renamed", "192.0.2.2"]).is_err());
    assert_eq!(std::fs::read(&path)?, before);
    assert!(call(&ctx, &["providers", "delete", "home"]).is_err());
    assert_eq!(std::fs::read(path)?, before);
    Ok(())
}

#[test]
fn bad_inputs_do_not_leak_or_write_data() {
    let (_dir, ctx) = fixture();
    for args in [
        vec!["providers", "add", " ", "192.0.2.1"],
        vec!["providers", "add", "test"],
        vec!["providers", "add", "test", "--doh", "https:///path"],
        vec!["providers", "add", "test", "--doh", "file:///tmp/secret"],
        vec![
            "providers",
            "add",
            "test",
            "--doh",
            "https://secret@dns.example/query",
        ],
        vec![
            "providers",
            "add",
            "test",
            "--doh",
            "https://dns.example/\nsecret",
        ],
        vec!["providers", "add", "test", "--dot", "dns..example"],
        vec!["providers", "add", "test", "--dot", "dns.example:853"],
        vec!["providers", "add", "test", "--ipv6", "2001:db8::1,secret"],
        vec!["providers", "add", "test", "999.1.1.1"],
        vec!["dns", "provider-add", "test", "--dot", "dns.example"],
        vec!["hosts", "provider-add", "test", "https://dns.example"],
    ] {
        let err = call(&ctx, &args).unwrap_err();
        assert!(!err.to_string().contains("secret"));
    }
    assert!(!ctx.data.join(USERS).exists());
}

#[test]
fn disabling_unblock_or_deleting_a_source_removes_only_its_bindings() -> Result<()> {
    let (_dir, ctx) = fixture();
    call(
        &ctx,
        &["providers", "add", "Home", "192.0.2.1", "--unblock"],
    )?;
    let source =
        json!({"id":"url-local","name":"Local","url":"https://file.example/hosts?token=private"});
    write_json(
        &ctx.data.join("hosts-sources.json"),
        &json!({"sources":[source]}),
    )?;
    write_json(
        &ctx.data.join("hosts.json"),
        &json!({
            "enabled":false,"assignments":{"url-local":true, "home":["a","b"],"comss":["keep"]}
        }),
    )?;
    assert!(!listing(&ctx)?.to_string().contains("private"));
    call(
        &ctx,
        &[
            "providers",
            "edit",
            "home",
            "Renamed",
            "192.0.2.2",
            "--unblock",
        ],
    )?;
    assert_eq!(hosts::assignments(&ctx)?["home"], json!(["a", "b"]));
    call(&ctx, &["providers", "edit", "home", "Renamed", "192.0.2.2"])?;
    assert_eq!(
        hosts::assignments(&ctx)?,
        json!({"url-local":true,"comss":["keep"]})
    );
    let state = call(&ctx, &["providers", "delete", "url-local"])?;
    assert_eq!(state["assignments"], json!({"comss":["keep"]}));
    assert!(
        listing(&ctx)?
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["id"] != "url-local")
    );
    assert_eq!(get(&ctx, "home")?["name"], "Renamed");
    Ok(())
}

#[test]
fn cli_dispatch_creates_a_single_private_snapshot_for_provider_changes() -> Result<()> {
    let (_dir, ctx) = fixture();
    let data = ctx.run(
        &[
            "providers",
            "add",
            "--filtering",
            "Home",
            "--ipv6=2001:db8::1",
        ]
        .map(str::to_owned),
    )?;
    assert_eq!(data["id"], "home");
    assert_eq!(data["filter"], true);
    assert_eq!(data["ipv6"], json!(["2001:db8::1"]));
    let snapshots = ctx.run(&["config", "backups"].map(str::to_owned))?;
    assert_eq!(snapshots.as_array().unwrap().len(), 1);
    assert_eq!(snapshots[0]["valid"], true);
    assert_eq!(snapshots[0]["kind"], "auto");
    assert_eq!(snapshots[0]["sections"], json!(["dns", "hosts"]));
    Ok(())
}
