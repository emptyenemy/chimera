//! Site and list checks. Each run takes one snapshot of the lists and PAC rules
//! so the registry and local results refer to the same set of targets.
mod local;
mod registry;

use crate::{Context, lists};
use anyhow::{Result, anyhow, bail, ensure};
use futures_util::{StreamExt, stream};
use ipnet::IpNet;
use serde_json::{Value, json};
use std::net::IpAddr;
use tokio::runtime::{Builder, Handle};
use tokio::sync::Semaphore;

fn wait<T: Send, F: Future<Output = Result<T>>>(work: impl FnOnce() -> F + Send) -> Result<T> {
    let run = || {
        let rt = Builder::new_current_thread().enable_all().build()?;
        let result = rt.block_on(work());
        // A timed-out system DNS job may still be finishing in the blocking pool.
        rt.shutdown_background();
        result
    };
    if Handle::try_current().is_ok() {
        std::thread::scope(|s| {
            s.spawn(run)
                .join()
                .map_err(|_| anyhow!("Check worker stopped"))?
        })
    } else {
        run()
    }
}

// Never forward URL paths, queries, credentials or unsupported schemes to
// either endpoint. IPv6 literals are kept unbracketed until URL construction.
fn host(ctx: &Context, text: &str) -> Result<String> {
    let text = text.trim();
    ensure!(
        !text.is_empty(),
        "{}",
        ctx.tr("err.blockcheck.empty_domain")
    );
    if let Ok(ip) = text.parse::<IpAddr>() {
        return Ok(ip.to_string());
    }
    let invalid = || {
        anyhow!(
            "{}",
            ctx.tr("msg.modules.domains.not_a_domain_empty_parts_or_invalid_characters")
        )
    };
    if text.contains(['\n', '\r', '\t', '\\'])
        || (text.contains('/') && lists::as_network(text).is_some())
    {
        return Err(invalid());
    }
    let url = if text.contains("://") {
        url::Url::parse(text)
    } else {
        url::Url::parse(&format!(
            "https://{}",
            text.trim_start_matches("*.").trim_start_matches('.')
        ))
    }
    .map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid());
    }
    match url.host().ok_or_else(invalid)? {
        url::Host::Ipv4(ip) => Ok(ip.to_string()),
        url::Host::Ipv6(ip) => Ok(ip.to_string()),
        url::Host::Domain(name) => {
            let name = name.trim_end_matches('.');
            if name.len() > 253
                || name.split('.').any(|label| {
                    label.is_empty()
                        || label.len() > 63
                        || label.starts_with('-')
                        || label.ends_with('-')
                        || !label
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                })
            {
                return Err(invalid());
            }
            Ok(name.to_owned())
        }
    }
}

fn parse_targets(ctx: &Context, text: &str) -> Result<Vec<String>> {
    // Commas and semicolons are legal URL path/query characters. Do not send
    // pieces of a pasted URL to third parties as separate checks.
    let mut targets = Vec::new();
    for token in text.split_whitespace() {
        if token.contains(['/', '?', '#', '@']) {
            targets.push(host(ctx, token)?);
        } else {
            for part in token.split([',', ';']).filter(|s| !s.is_empty()) {
                targets.push(host(ctx, part)?);
            }
        }
    }
    Ok(targets)
}

#[derive(Default)]
struct Rules {
    domains: Vec<String>,
    networks: Vec<IpNet>,
}

impl Rules {
    fn load(ctx: &Context, names: &[String]) -> Result<Self> {
        let (domains, networks) = lists::split_lists(ctx, names)?;
        Ok(Self {
            domains,
            networks: networks.iter().filter_map(|s| s.parse().ok()).collect(),
        })
    }
    fn matches(&self, target: &str) -> bool {
        if let Ok(ip) = target.parse::<IpAddr>() {
            self.networks.iter().any(|net| net.contains(&ip))
        } else {
            lists::covered_by(target, &self.domains)
        }
    }
}

struct Pac {
    port: u16,
    proxy: Rules,
    direct: Rules,
}
impl Pac {
    fn load(ctx: &Context, port: u16, proxy: &[String], direct: &[String]) -> Result<Self> {
        ensure!(port != 0, "Invalid SOCKS port");
        Ok(Self {
            port,
            proxy: Rules::load(ctx, proxy)?,
            direct: Rules::load(ctx, direct)?,
        })
    }
    fn port(&self, target: &str) -> Option<u16> {
        (self.proxy.matches(target) && !self.direct.matches(target)).then_some(self.port)
    }
}

fn cloudflare(ctx: &Context) -> Vec<IpNet> {
    lists::load_list(ctx, "cloudflare")
        .unwrap_or_default()
        .iter()
        .filter_map(|s| lists::as_network(s))
        .collect()
}

struct Routes {
    pac: Option<Pac>,
    cdn: Vec<IpNet>,
}
impl Routes {
    fn snapshot(ctx: &Context) -> Result<Self> {
        let pac = crate::proxy::pac_route(ctx)?
            .map(|(port, proxy, direct)| Pac::load(ctx, port, &proxy, &direct))
            .transpose()?;
        Ok(Self {
            pac,
            cdn: cloudflare(ctx),
        })
    }
    async fn probe(&self, ctx: &Context, target: &str) -> Result<Value> {
        let port = self.pac.as_ref().and_then(|pac| pac.port(target));
        local::check(ctx, target, port, &self.cdn).await
    }
}

/// Direct HTTPS reachability or through an explicitly selected local SOCKS5 port.
pub fn local(ctx: &Context, target: &str, socks_port: Option<u16>) -> Result<Value> {
    let target = host(ctx, target)?;
    let cdn = cloudflare(ctx);
    wait(|| local::check(ctx, &target, socks_port, &cdn))
}

/// HTTPS reachability following the active PAC or native system route.
pub fn reach(ctx: &Context, target: &str) -> Result<Value> {
    let target = host(ctx, target)?;
    let routes = Routes::snapshot(ctx)?;
    wait(|| routes.probe(ctx, &target))
}

/// One runtime and one immutable routing snapshot per measurement.
/// Completion order never changes which service receives a measurement.
pub(crate) fn reach_batch(
    ctx: &Context,
    targets: &[&str],
    checkpoint: impl Fn() -> Result<()> + Sync,
) -> Result<Vec<Value>> {
    let routes = Routes::snapshot(ctx)?;
    wait(|| async {
        let mut results = vec![Value::Null; targets.len()];
        let mut pending = stream::iter(targets.iter().enumerate())
            .map(|(i, raw)| {
                let routes = &routes;
                async move {
                    let value = match host(ctx, raw) {
                        Ok(target) => routes.probe(ctx, &target).await.unwrap_or_default(),
                        Err(_) => Value::Null,
                    };
                    (i, value)
                }
            })
            .buffer_unordered(16);
        let mut timer = tokio::time::interval(std::time::Duration::from_millis(150));
        loop {
            tokio::select! {
                item=pending.next()=>match item{
                    Some((index,value))=>results[index]=value,
                    None=>break,
                },
                _=timer.tick()=>checkpoint()?,
            }
        }
        Ok(results)
    })
}

pub fn registry(ctx: &Context, target: &str) -> Result<Value> {
    let target = host(ctx, target)?;
    wait(|| async { registry::check(ctx, &registry::client()?, &target).await })
}

pub fn status(force: bool) -> Result<Value> {
    wait(|| registry::status(force))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Only {
    Local,
    Registry,
    Both,
}

fn parse(args: &[String]) -> Result<(&str, Only)> {
    let mut args = args.iter().map(String::as_str);
    let mut name = None;
    let mut only = Only::Both;
    while let Some(arg) = args.next() {
        if arg == "--only" || arg.starts_with("--only=") {
            ensure!(only == Only::Both, "Duplicate --only");
            only = match arg.strip_prefix("--only=").or_else(|| args.next()) {
                Some("local") => Only::Local,
                Some("registry") => Only::Registry,
                _ => bail!("--only local|registry"),
            };
        } else {
            ensure!(
                !arg.starts_with("--") && name.is_none(),
                "check site|list <target> [--only local|registry]"
            );
            name = Some(arg);
        }
    }
    Ok((name.ok_or_else(|| anyhow!("Missing target"))?, only))
}

fn outcome(result: Result<Value>) -> Value {
    result.unwrap_or_else(|e| json!({"error":e.to_string()}))
}

/// Invalid rows keep a safe identifier for the UI, never the original text
/// (the user may have pasted a private subscription URL).
type Target = Result<String, (String, anyhow::Error)>;

fn list_target(ctx: &Context, entry: &str, index: usize) -> Target {
    if entry.contains('/')
        && let Some(net) = lists::as_network(entry)
    {
        let detail = if ctx.lang == "ru" {
            "Укажите отдельный IP-адрес. Проверка целой подсети не поддерживается."
        } else {
            "Enter a single IP address. Subnets cannot be checked as websites."
        };
        return Err((net.to_string(), anyhow!(detail)));
    }
    host(ctx, entry).map_err(|error| (format!("#{}", index + 1), error))
}

struct Checks<'a> {
    ctx: &'a Context,
    routes: Option<Routes>,
    client: Option<reqwest::Client>,
    slots: Semaphore,
}
impl Checks<'_> {
    async fn row(&self, target: Target) -> Value {
        let target = match target {
            Ok(name) => name,
            Err((label, err)) => {
                let mut row = json!({"domain":label});
                let error = json!({"error":err.to_string()});
                if self.routes.is_some() {
                    row["local"] = error.clone()
                }
                if self.client.is_some() {
                    row["registry"] = error
                }
                return row;
            }
        };
        let local = async {
            let routes = self.routes.as_ref()?;
            Some(outcome(routes.probe(self.ctx, &target).await))
        };
        let online = async {
            let client = self.client.as_ref()?;
            let _slot = self.slots.acquire().await.ok()?;
            Some(outcome(registry::check(self.ctx, client, &target).await))
        };
        let (local, online) = tokio::join!(local, online);
        let mut row = json!({"domain":target});
        if let Some(value) = local {
            row["local"] = value;
        }
        if let Some(value) = online {
            row["registry"] = value;
        }
        row
    }
}

async fn collect<F: Future<Output = Value>>(
    jobs: impl ExactSizeIterator<Item = F>,
    send: impl Fn(usize, usize, &Value),
) -> Vec<Value> {
    let total = jobs.len();
    let mut rows = vec![Value::Null; total];
    let mut running = stream::iter(jobs.enumerate().map(|(i, f)| async move { (i, f.await) }))
        .buffer_unordered(8);
    let mut completed = 0;
    while let Some((i, row)) = running.next().await {
        completed += 1;
        send(completed, total, &row);
        rows[i] = row;
    }
    rows
}

/// Progress arrives in completion order; the final snapshot follows input order.
pub fn run_with_progress(
    ctx: &Context,
    args: &[String],
    send: impl Fn(usize, usize, &Value) + Send + Sync,
) -> Result<Value> {
    let action = args.get(1).map(String::as_str);
    if action == Some("status") && args.len() == 2 {
        return status(false);
    }
    let (name, only) = match action {
        Some("site" | "list") => parse(&args[2..])?,
        Some("status") | None => bail!("check site|list|status"),
        _ => parse(&args[1..])?,
    };
    let list = action == Some("list");
    let targets: Vec<Target> = if list {
        let entries = lists::load_list(ctx, name)?;
        ensure!(
            !entries.is_empty(),
            "{}",
            ctx.tr("cli.err.list_no_domains").replace("{name}", name)
        );
        entries
            .iter()
            .enumerate()
            .map(|(i, s)| list_target(ctx, s, i))
            .collect()
    } else {
        let targets = parse_targets(ctx, name)?;
        ensure!(
            !targets.is_empty(),
            "{}",
            ctx.tr("err.blockcheck.empty_domain")
        );
        targets.into_iter().map(Ok).collect()
    };
    let routes = (only != Only::Registry)
        .then(|| Routes::snapshot(ctx))
        .transpose()?;
    let mut results = wait(|| async {
        let client = (only != Only::Local).then(registry::client).transpose()?;
        let checks = Checks {
            ctx,
            routes,
            client,
            slots: Semaphore::new(4),
        };
        Ok(collect(targets.into_iter().map(|target| checks.row(target)), send).await)
    })?;
    if list {
        Ok(json!({"list":name,"results":results}))
    } else if results.len() == 1 {
        Ok(results.remove(0))
    } else {
        Ok(json!({"results":results}))
    }
}

pub fn run(ctx: &Context, args: &[String]) -> Result<Value> {
    run_with_progress(ctx, args, |_, _, _| {})
}

/// Keep the default terminal view to one line per host. Full registry metadata
/// (provider, daily complaints, reverse records) stays available with --json.
pub fn render(ctx: &Context, data: &Value) -> String {
    let tr = |ru: &'static str, en: &'static str| if ctx.lang == "ru" { ru } else { en };
    let scalar = |v: &Value| match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => "—".into(),
    };
    if data.get("version").is_some() {
        return format!(
            "CheburCheck {}  ·  {} {}  ·  IPv4 {}  ·  {} {}",
            scalar(&data["version"]),
            tr("Доменов", "Domains"),
            scalar(&data["domain_count"]),
            scalar(&data["v4_count"]),
            tr("Обновлено", "Updated"),
            scalar(&data["last_update"])
        );
    }
    let rows = data["results"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(data));
    let mut lines = Vec::with_capacity(rows.len());
    for row in rows {
        let mut parts = vec![scalar(&row["domain"])];
        let local = &row["local"];
        if !local.is_null() {
            let state = match local["status"].as_str().unwrap_or_default() {
                "ok" => tr("открывается", "reachable"),
                "denied" => tr("отказ сайта", "access denied"),
                "challenge" => tr("проверка Cloudflare", "Cloudflare challenge"),
                "dns" => tr("ошибка DNS", "DNS failure"),
                "blocked" => tr("нет ответа", "no response"),
                _ => tr("ошибка проверки", "check failed"),
            };
            let mut details = vec![state.to_owned()];
            if let Some(ip) = local["ip"].as_str() {
                details.push(ip.to_owned())
            }
            if let Some(ms) = local["ms"].as_u64() {
                details.push(format!("{ms} {}", tr("мс", "ms")))
            }
            if let Some(text) = local["error"].as_str().or_else(|| local["reason"].as_str())
                && !matches!(text, "IPv4" | "IPv6" | "")
            {
                details.push(text.to_owned())
            }
            parts.push(details.join(", "));
        }
        let registry = &row["registry"];
        if !registry.is_null() {
            let state = match registry["status"].as_str().unwrap_or_default() {
                "blocked" => tr("есть в реестре", "listed in registry"),
                "free" => tr("в реестре нет", "not listed"),
                "rate" => tr("лимит запросов", "rate limited"),
                _ => registry["error"]
                    .as_str()
                    .unwrap_or(tr("нет ответа", "no response")),
            };
            parts.push(format!("CheburCheck · {state}"));
        }
        lines.push(parts.join("  |  "));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn terminal_report_preserves_independent_outcomes() {
        let mut ctx = Context::new(Default::default());
        let data = json!({"results":[{"domain":"example.org","local":{"status":"ok","ms":17,"reason":"IPv4"},"registry":{"status":"blocked"}},
            {"domain":"second.example","registry":{"status":"rate"}}]});
        let ru = render(&ctx, &data);
        assert!(ru.contains("открывается, 17 мс"));
        assert!(ru.contains("есть в реестре"));
        assert_eq!(ru.lines().count(), 2);
        ctx.lang = "en".into();
        let en = render(&ctx, &data);
        assert!(en.contains("reachable, 17 ms"));
        assert!(en.contains("listed in registry"));
        assert!(en.contains("rate limited"));
        assert!(!en.contains("IPv4"));
    }

    #[test]
    fn parse_flags_before_or_after_target() {
        for (args, expected) in [
            (vec!["site.example"], Only::Both),
            (vec!["--only", "local", "site.example"], Only::Local),
            (vec!["site.example", "--only=registry"], Only::Registry),
        ] {
            assert_eq!(
                parse(&args.into_iter().map(String::from).collect::<Vec<_>>()).unwrap(),
                ("site.example", expected)
            );
        }
        for args in [
            vec![],
            vec!["site.example", "--only"],
            vec!["site.example", "--only", "other"],
            vec!["a", "b"],
            vec!["--unknown", "domain"],
        ] {
            assert!(parse(&args.into_iter().map(String::from).collect::<Vec<_>>()).is_err());
        }
    }

    #[test]
    fn parse_only_hosts_never_paths_or_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::new(dir.path().into());
        assert_eq!(
            parse_targets(
                &ctx,
                "EXAMPLE.org,домен.рф;[::1] https://site.example:8080/a,b?token=z;stuff"
            )
            .unwrap(),
            ["example.org", "xn--d1acufc.xn--p1ai", "::1", "site.example"]
        );
        for input in [
            "",
            "ftp://example.org",
            "https://u:pw@site.example",
            "user@example.org",
            "example.org\r\nInjected:token",
            "192.0.2.0/24",
        ] {
            assert!(host(&ctx, input).is_err());
        }
    }

    #[test]
    fn pac_checks_domains_ips_and_direct_exclusions() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::new(dir.path().into());
        let lists = dir.path().join("lists");
        std::fs::create_dir(&lists).unwrap();
        std::fs::write(
            lists.join("sample.txt"),
            "example.org\n192.0.2.0/24\n2001:db8::/32\n",
        )
        .unwrap();
        std::fs::write(lists.join("direct.txt"), "bank.example.org\n192.0.2.8\n").unwrap();
        let pac = Pac::load(&ctx, 3001, &["sample".into()], &["direct".into()]).unwrap();
        for host in ["example.org", "sub.example.org", "192.0.2.1", "2001:db8::1"] {
            assert_eq!(pac.port(host), Some(3001));
        }
        for host in [
            "badexample.org",
            "bank.example.org",
            "192.0.2.8",
            "2001:db9::1",
        ] {
            assert_eq!(pac.port(host), None);
        }
        assert!(Pac::load(&ctx, 0, &[], &[]).is_err());
    }

    #[test]
    fn invalid_entries_keep_a_safe_row_identifier() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::new(dir.path().into());
        let (label, error) = list_target(&ctx, "https://user:pw@site.example", 2).unwrap_err();
        assert_eq!(label, "#3");
        assert!(!error.to_string().contains("pw"));
        let (label, _) = list_target(&ctx, "192.0.2.42/24", 0).unwrap_err();
        assert_eq!(label, "192.0.2.0/24");
    }

    #[test]
    fn cloudflare_snapshot_handles_both_address_families_and_file_replacements() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::new(dir.path().into());
        assert!(cloudflare(&ctx).is_empty());
        std::fs::create_dir(dir.path().join("lists")).unwrap();
        let path = dir.path().join("lists/cloudflare.txt");
        std::fs::write(&path, "192.0.2.0/24\n2001:db8::/32\nsite.example\n").unwrap();
        let nets = cloudflare(&ctx);
        assert_eq!(nets.len(), 2);
        assert!(nets[0].contains(&"192.0.2.1".parse::<IpAddr>().unwrap()));
        assert!(nets[1].contains(&"2001:db8::1".parse::<IpAddr>().unwrap()));
        std::fs::write(&path, "127.0.0.1\n").unwrap();
        assert_eq!(cloudflare(&ctx), ["127.0.0.1/32".parse::<IpNet>().unwrap()]);
    }

    #[test]
    fn empty_list_fails_without_network_access() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::new(dir.path().into());
        std::fs::create_dir(dir.path().join("lists")).unwrap();
        std::fs::write(dir.path().join("lists/sample.txt"), "# nothing\n").unwrap();
        let args = ["check", "list", "sample"].map(str::to_string);
        assert!(run(&ctx, &args).is_err());
    }

    #[tokio::test]
    async fn progress_reports_each_completion_while_results_keep_the_original_order() {
        let jobs = (0..4).map(|id| async move {
            if id == 0 {
                tokio::task::yield_now().await
            }
            json!(id)
        });
        let log = RefCell::new(vec![]);
        let rows = collect(jobs, |done, total, row| {
            log.borrow_mut().push((done, total, row.clone()))
        })
        .await;
        assert_eq!(rows, json!([0, 1, 2, 3]).as_array().unwrap().clone());
        let log = log.into_inner();
        assert_eq!(log.len(), 4);
        assert_eq!(log.last(), Some(&(4, 4, json!(0))));
    }

    #[tokio::test]
    async fn synchronous_entry_point_can_be_called_in_an_existing_runtime() {
        assert_eq!(wait(|| async { Ok(42) }).unwrap(), 42);
    }
}
