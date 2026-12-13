use super::*;
use serde_json::json;
use std::io::BufRead;
use tempfile::tempdir;

fn words(s: &str) -> Vec<String> {
    s.split_ascii_whitespace().map(str::to_owned).collect()
}

fn server() -> Result<(tempfile::TempDir, Context, Server)> {
    let temp = tempdir()?;
    let ctx = Context::new(temp.path().to_owned());
    let owner = Server::start(&ctx)?;
    Ok((temp, ctx, owner))
}

fn legacy(
    owner: &Server,
    method: &str,
    path: &str,
    headers: &str,
    payload: Value,
) -> Result<(u16, Value)> {
    let port = owner.info.port;
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    let bytes = if payload.is_null() {
        Vec::new()
    } else {
        serde_json::to_vec(&payload)?
    };
    write!(
        socket,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\n{headers}\r\n",
        bytes.len()
    )?;
    socket.write_all(&bytes)?;
    let mut input = std::io::BufReader::new(socket);
    let mut line = String::new();
    input.read_line(&mut line)?;
    let code = line
        .split_ascii_whitespace()
        .nth(1)
        .context("status")?
        .parse()?;
    loop {
        line.clear();
        ensure!(input.read_line(&mut line)? > 0, "incomplete response");
        if line == "\r\n" {
            break;
        }
    }
    Ok((code, serde_json::from_reader(input)?))
}

#[test]
fn discovery_exclusive_and_private() -> Result<()> {
    let (_temp, ctx, owner) = server()?;
    assert!(Server::start(&ctx).is_err());
    let path = ctx.data.join("control.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(path.metadata()?.mode() & 0o777, 0o600);
    }
    assert!(request(&ctx, &words("lists show"))?.is_some());
    drop(owner);
    assert!(!path.exists());
    assert!(request(&ctx, &words("lists show"))?.is_none());
    Ok(())
}

#[test]
fn discovery_wont_overwrite_or_delete_other_owner() -> Result<()> {
    let (_temp, ctx, owner) = server()?;
    let path = ctx.data.join("control.json");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let mut replaced = Discovery::new(listener.local_addr()?.port())?;
    replaced.rust = false;
    replaced.write(&path)?;
    drop(owner);
    assert!(path.exists());
    assert!(Server::start(&ctx).is_err());
    assert!(request(&ctx, &words("lists show")).is_err());
    assert!(path.exists());
    Ok(())
}

#[test]
fn client_authenticates_listener_before_command() -> Result<()> {
    let (_temp, ctx, owner) = server()?;
    let path = ctx.data.join("control.json");
    let wrong = Discovery::new(owner.info.port)?;
    wrong.write(&path)?;
    assert!(request(&ctx, &words("lists create x")).is_err());
    assert!(!ctx.root.join("lists/x.txt").exists());
    Ok(())
}

#[test]
fn host_origin_and_token_checks() -> Result<()> {
    let (_temp, _ctx, owner) = server()?;
    let valid = format!("X-Chimera-Token: {}\r\n", owner.info.token);
    for headers in [
        String::new(),
        "X-Chimera-Token: invalid\r\n".into(),
        format!("{valid}Origin: https://bad.invalid\r\n"),
        format!("{valid}Host: bad.invalid\r\n"),
        format!("{valid}{valid}"),
    ] {
        assert_eq!(
            legacy(&owner, "GET", "/hello", &headers, Value::Null)?.0,
            403
        );
    }
    let (status, result) = legacy(&owner, "GET", "/hello", &valid, Value::Null)?;
    assert_eq!(status, 200);
    assert_eq!(result["protocol"], crate::PROTOCOL);
    assert_eq!(result["pid"], std::process::id());
    Ok(())
}

#[test]
fn legacy_subset_and_local_only_commands() -> Result<()> {
    let (_temp, ctx, owner) = server()?;
    let header = format!("X-Chimera-Token: {}\r\n", owner.info.token);
    let body = json!({"method":"lists_all","args":"[]"});
    let (_, response) = legacy(&owner, "POST", "/api", &header, body)?;
    assert_eq!(response["data"], json!([]));
    for data in [
        json!({"method":"open_url","args":["x"]}),
        json!({"method":"_private"}),
        json!({"method":"config_set","args":["interface","service"]}),
    ] {
        let (_, reply) = legacy(&owner, "POST", "/api", &header, data)?;
        assert_eq!(reply["code"], "forbidden");
    }
    assert!(request(&ctx, &words("service status")).is_err());
    assert!(request(&ctx, &words("tui")).is_err());
    assert!(request(&ctx, &words("@bad-action")).is_err());
    Ok(())
}

#[test]
fn server_never_uses_client_file_paths_or_stdin() -> Result<()> {
    let (_temp, ctx, _owner) = server()?;
    for cmd in [
        "lists save test --file path",
        "lists save test --file - --file path",
        "lists save test",
        "config export --file path",
        "config export --file=path",
        "winws strategy-import path",
        "winws strategy-save name path",
        "config import path",
        "proxy link -",
    ] {
        let error = commands::dispatch(&ctx, "/command", json!({"args":words(cmd)})).unwrap_err();
        assert!(
            error.is::<commands::Forbidden>() || error.to_string().contains("Duplicate"),
            "{cmd}"
        );
    }
    Ok(())
}

#[test]
fn bounded_upload_and_readback() -> Result<()> {
    let (tmp, ctx, _owner) = server()?;
    let source = tmp.path().join("input");
    let mut args = words("lists save demo --file");
    args.push(source.to_string_lossy().to_string());
    fs::write(&source, vec![0u8; MAX_FILE + 1])?;
    assert!(request(&ctx, &args).is_err());
    let text = "example.com\n# тест\n";
    fs::write(&source, text)?;
    let payload = commands::Upload::prepare(&ctx, &args)?;
    assert_eq!(payload.body["args"][4], "-");
    let result = request(&ctx, &args)?.context("missing owner")?;
    assert_eq!(result["name"], "demo");
    let output = request(&ctx, &words("lists show demo"))?.context("no owner")?;
    assert_eq!(output["content"], text);
    Ok(())
}

#[test]
fn redact_nested_credentials() {
    let ctx = Context::new(PathBuf::new());
    let mut data = json!({"items":[{"link":"demo://test-credential"},{"subscription":"test-credential"}],"link":"tg://local"});
    commands::redact(&ctx, &mut data);
    assert!(!data.to_string().contains("test-credential"));
    assert_eq!(data["link"], "tg://local");
}

#[test]
fn drain_rejects_dual_owner_and_offline_mutation() -> Result<()> {
    let (_temp, ctx, mut owner) = server()?;
    owner.drain();
    assert!(ctx.data.join("control.json").exists());
    assert!(Server::start(&ctx).is_err());
    assert!(request(&ctx, &words("lists create x")).is_err());
    drop(owner);
    assert!(request(&ctx, &words("lists create x"))?.is_none());
    Ok(())
}

#[test]
fn legacy_tuning_options_require_explicit_valid_methods() -> Result<()> {
    let valid = [json!(["video"]), json!("smart"), json!(["dns", "proxy"])];
    assert_eq!(
        super::legacy::tuning_args(&valid)?,
        words("fix run video --smart --only dns,proxy")
    );
    assert_eq!(
        super::legacy::tuning_args(&[Value::Null, json!("fast"), Value::Null])?,
        words("fix run")
    );
    assert!(super::legacy::tuning_args(&[json!(["--smart"])]).is_err());
    assert!(super::legacy::tuning_args(&[Value::Null, json!("fast"), json!(["unknown"])]).is_err());
    assert!(super::legacy::tuning_args(&[Value::Null, json!("fast"), json!([])]).is_err());
    Ok(())
}

#[test]
fn malformed_or_unbounded_frames_fail_closed() -> Result<()> {
    let (_temp, ctx, owner) = server()?;
    let header = format!("X-Chimera-Token: {}\r\n", owner.info.token);
    for append in [
        "Transfer-Encoding: chunked\r\n".to_string(),
        format!("Content-Length: {}\r\n", MAX_REQUEST + 1),
    ] {
        let (status, _) = legacy(
            &owner,
            "POST",
            "/command",
            &format!("{header}{append}"),
            Value::Null,
        )?;
        assert_eq!(status, 400);
    }
    let (status, _) = legacy(&owner, "POST", "/api", &header, json!([]))?;
    assert_eq!(status, 400);
    let hello = request(&ctx, &words("@hello"))?.context("no owner")?;
    assert_eq!(hello["protocol"], crate::PROTOCOL);
    Ok(())
}

#[test]
fn export_path_stays_on_caller_side() -> Result<()> {
    let tmp = tempdir()?;
    let ctx = Context::new(tmp.path().to_owned());
    let mut args = words("config export --sections lists --file");
    let path = tmp.path().join("demo.chimera");
    args.push(path.to_string_lossy().to_string());
    let upload = commands::Upload::prepare(&ctx, &args)?;
    assert_eq!(
        upload.body["args"],
        json!(["config", "export", "--sections", "lists"])
    );
    assert!(!path.exists());
    upload.finish(json!({"config":"test"}))?;
    assert_eq!(fs::read_to_string(path)?, "test");
    Ok(())
}

#[test]
fn legacy_log_offsets_remain_in_raw_bytes_after_masking() -> Result<()> {
    let (_temp, ctx, _owner) = server()?;
    let read =
        |offset: u64| commands::dispatch(&ctx, "/api", json!({"method":"tg_log","args":[offset]}));
    assert_eq!(read(12)?["reset"], true);
    let dir = ctx.data.join("logs");
    fs::create_dir_all(&dir)?;
    let path = dir.join("tgproxy.log");
    let text = "\x1b[32mready\x1b[0m\nsecret=not-public\n";
    fs::write(&path, text)?;
    let first = read(0)?;
    assert_eq!(first["offset"], text.len());
    assert_eq!(first["data"], "ready\nsecret=***\n");
    assert_eq!(read(24)?["data"], "");
    fs::write(&path, format!("{text}updated\n"))?;
    assert_eq!(read(text.len() as u64)?["data"], "updated\n");
    fs::write(&path, "new\n")?;
    assert_eq!(read(text.len() as u64)?["reset"], true);
    Ok(())
}

#[test]
fn legacy_schema_conversion_keeps_types_and_omits_nulls() -> Result<()> {
    use super::legacy::arguments;
    assert_eq!(
        arguments(
            "tg_set_config",
            &[json!("localhost"), json!(1443), Value::Null, json!(false)]
        )?,
        words("tg config --host localhost --port 1443 --autostart false")
    );
    assert_eq!(
        arguments(
            "trial_start",
            &[
                json!("strategy"),
                json!("demo"),
                json!(30),
                json!(["one.example", "two.example"])
            ]
        )?,
        words("trial start strategy demo --seconds 30 --domains one.example,two.example")
    );
    assert_eq!(
        arguments("autotune_diagnose", &[Value::Null])?,
        words("fix check")
    );
    assert_eq!(
        arguments("hosts_set_enabled", &[Value::Bool(false)])?,
        words("hosts off")
    );
    assert!(arguments("proxy_set_lists", &[json!(["--file"])]).is_err());
    Ok(())
}
