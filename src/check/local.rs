//! Observe a normal GET over TLS, including the first 64 KiB of the body.
//! A working handshake alone does not demonstrate that a page is usable.
use crate::Context;
use anyhow::Result;
use futures_util::{FutureExt, StreamExt, stream::FuturesUnordered};
use reqwest::{Client, Proxy, header::HeaderMap, redirect::Policy};
use serde_json::{Value, json};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};
use tokio::time::timeout;

const CONNECT: Duration = Duration::from_secs(4);
const DEADLINE: Duration = Duration::from_secs(5);
const STALL: Duration = Duration::from_millis(2500);
const MAX_ADDRS: usize = 6;
const BODY_PROBE: usize = 64 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Ok,
    Challenge(u16),
    Denied(u16),
    Stalled(usize),
    Failed(&'static str),
}

impl Verdict {
    fn rank(&self) -> u8 {
        match self {
            Self::Ok => 3,
            Self::Challenge(_) => 2,
            Self::Denied(_) => 1,
            _ => 0,
        }
    }

    fn detail(&self, ctx: &Context, ip: Option<IpAddr>) -> (&'static str, String) {
        let tr = |key: &str| ctx.tr(&format!("msg.modules.blockcheck.{key}"));
        match self {
            Self::Ok => (
                "ok",
                match ip {
                    None => tr("through_proxy"),
                    Some(IpAddr::V4(_)) => "IPv4".to_owned(),
                    Some(IpAddr::V6(_)) => "IPv6".to_owned(),
                },
            ),
            Self::Challenge(code) => ("challenge", format!("HTTP {code} (Cloudflare)")),
            Self::Denied(code) => (
                "denied",
                tr("http_site_refused_the_request").replace("{p0}", &code.to_string()),
            ),
            Self::Failed(key) => ("blocked", tr(key)),
            Self::Stalled(bytes) => (
                "blocked",
                tr("transfer_stalled").replace("{kb}", &((*bytes / 1024).max(1)).to_string()),
            ),
        }
    }
}

fn addresses(addrs: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let mut result = Vec::new();
    for addr in addrs {
        if !result.contains(&addr) {
            result.push(addr)
        }
    }
    result.sort_by_key(SocketAddr::is_ipv6);
    result.truncate(MAX_ADDRS);
    result
}

fn header_result(code: u16, headers: &HeaderMap) -> Option<Verdict> {
    if (400..600).contains(&code) {
        if headers
            .get_all("cf-mitigated")
            .iter()
            .any(|v| v.as_bytes().eq_ignore_ascii_case(b"challenge"))
        {
            Some(Verdict::Challenge(code))
        } else {
            Some(Verdict::Denied(code))
        }
    } else if (200..400).contains(&code) {
        None
    } else {
        Some(Verdict::Failed("not_an_http_response"))
    }
}

// Read framing (Content-Length, final chunk, close) is handled by hyper.
// Stop at the threshold even if the server doesn't close the connection.
async fn body_probe<C, E>(next: impl AsyncFnMut() -> Result<Option<C>, E>) -> Verdict
where
    C: AsRef<[u8]>,
{
    let mut next = next;
    let mut size = 0;
    while size < BODY_PROBE {
        match timeout(STALL, next()).await {
            Ok(Ok(Some(chunk))) => size += chunk.as_ref().len(),
            Ok(Ok(None)) => break,
            _ => return Verdict::Stalled(size),
        }
    }
    Verdict::Ok
}

#[derive(Clone, Copy)]
enum Route {
    Direct(SocketAddr),
    Socks(u16),
}

async fn request(target: &str, route: Route) -> Result<Verdict> {
    // Diagnostic connection only: do not send cookies, credentials, query strings
    // or follow redirects. Treat a substitute certificate as a reachable endpoint
    // just as the original checker did. Registry requests always verify certificates.
    let mut builder = Client::builder()
        .no_proxy()
        .no_gzip()
        .http1_only()
        .redirect(Policy::none())
        .danger_accept_invalid_certs(true)
        .connect_timeout(CONNECT)
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64)");
    builder = match route {
        Route::Direct(addr) => builder.resolve(target, addr),
        // socks5h keeps resolution on the proxy side.
        Route::Socks(port) => builder.proxy(Proxy::all(format!("socks5h://127.0.0.1:{port}"))?),
    };
    let url = if target.contains(':') {
        format!("https://[{target}]/")
    } else {
        format!("https://{target}/")
    };
    let sent = builder
        .build()?
        .get(url)
        .header("Connection", "close")
        .send()
        .await;
    let mut response = match sent {
        Ok(resp) => resp,
        Err(e) => {
            return Ok(Verdict::Failed(match route {
                Route::Socks(_) if e.is_timeout() => "local_proxy_timeout",
                _ if e.is_timeout() => "no_response_to_the_request_dpi",
                _ if e.is_connect() => "tls_connection_closed_dpi",
                _ => "connection_closed_during_the_request_dpi",
            }));
        }
    };
    if let Some(result) = header_result(response.status().as_u16(), response.headers()) {
        return Ok(result);
    }
    Ok(body_probe(async || response.chunk().await).await)
}

async fn race(target: &str, addrs: Vec<SocketAddr>) -> Result<(Option<IpAddr>, Verdict)> {
    let mut pending = addrs
        .into_iter()
        .map(|addr| async move { (addr.ip(), request(target, Route::Direct(addr)).await) })
        .collect::<FuturesUnordered<_>>();
    let mut best = (None, Verdict::Failed("timeout"));
    while let Some((ip, verdict)) = pending.next().await {
        best = (Some(ip), verdict?);
        // Prefer a complete response over a challenge or refusal from a different
        // address in the same batch. Drop outstanding futures on the first reply.
        while let Some(Some((ip, verdict))) = pending.next().now_or_never() {
            let verdict = verdict?;
            if verdict.rank() >= best.1.rank() {
                best = (Some(ip), verdict)
            }
        }
        if best.1.rank() > 0 {
            break;
        }
    }
    Ok(best)
}

pub(super) async fn check(
    ctx: &Context,
    target: &str,
    socks_port: Option<u16>,
    cdn: &[ipnet::IpNet],
) -> Result<Value> {
    let start = Instant::now();
    let (ip, result) = if let Some(port) = socks_port {
        let verdict = timeout(DEADLINE, request(target, Route::Socks(port)))
            .await
            .unwrap_or(Ok(Verdict::Failed("local_proxy_timeout")))?;
        (None, verdict)
    } else {
        let resolved = timeout(DEADLINE, tokio::net::lookup_host((target, 443))).await;
        let no_answers = matches!(resolved, Ok(Ok(_)));
        let addrs = match resolved {
            Ok(Ok(iter)) => addresses(iter),
            _ => vec![],
        };
        if addrs.is_empty() {
            let why = if no_answers {
                "no_addresses"
            } else {
                "does_not_resolve"
            };
            return Ok(
                json!({"target":target,"status":"dns","ip":null,"ms":start.elapsed().as_millis(),
                         "reason":ctx.tr(&format!("msg.modules.blockcheck.{why}"))}),
            );
        }
        let last = addrs.last().map(|a| a.ip());
        timeout(DEADLINE, race(target, addrs))
            .await
            .unwrap_or(Ok((last, Verdict::Failed("timeout"))))?
    };
    let (status, reason) = result.detail(ctx, ip);
    let mut row = json!({"target":target, "status":status, "ip":ip,
                       "ms":start.elapsed().as_millis(), "reason":reason});
    if socks_port.is_some() {
        row["via"] = json!("proxy");
    }
    if ip.is_some_and(|ip| cdn.iter().any(|net| net.contains(&ip))) {
        row["cdn"] = json!("cloudflare");
    }
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn addresses_are_unique_v4_first_and_bounded() {
        let addrs = [
            "[::1]:443",
            "127.0.0.1:443",
            "127.0.0.1:443",
            "[::1]:443",
            "[::2]:443",
            "[::3]:443",
            "[::4]:443",
            "[::5]:443",
            "[::6]:443",
        ]
        .map(|s| s.parse().unwrap());
        let ordered = addresses(addrs);
        assert_eq!(ordered.len(), MAX_ADDRS);
        assert_eq!(ordered[0], addrs[1]);
        assert_eq!(ordered[1], addrs[0]);
        assert_eq!(ordered[2], addrs[4]);
    }

    #[test]
    fn distinguishes_refusals_and_challenges() {
        let mut headers = HeaderMap::new();
        assert_eq!(header_result(403, &headers), Some(Verdict::Denied(403)));
        headers.insert("Cf-Mitigated", "Challenge".parse().unwrap());
        assert_eq!(header_result(403, &headers), Some(Verdict::Challenge(403)));
        assert_eq!(header_result(301, &headers), None);
        assert_eq!(header_result(200, &headers), None);
    }

    #[tokio::test]
    async fn stalls_and_resets_at_16k_count_as_blocks() {
        let mut reads = [Ok(Some(vec![0u8; 8192])), Ok(Some(vec![1; 8192])), Err(())].into_iter();
        assert_eq!(
            body_probe(async || reads.next().unwrap()).await,
            Verdict::Stalled(16384)
        );
    }

    #[tokio::test]
    async fn stops_at_eof_or_cutoff_without_an_extra_read() {
        let mut reads = [Ok::<_, ()>(Some(vec![0u8; 32])), Ok(None)].into_iter();
        assert_eq!(
            body_probe(async || reads.next().unwrap()).await,
            Verdict::Ok
        );
        let mut reads = [Ok::<_, ()>(Some(vec![0u8; 16384])); 1]
            .into_iter()
            .cycle()
            .take(4);
        assert_eq!(
            body_probe(async || reads.next().unwrap()).await,
            Verdict::Ok
        );
        assert!(reads.next().is_none());
    }
}
