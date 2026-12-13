//! Opt-in, LAN-only companion for the embedded web interface. Credentials
//! live for one server lifetime. No cookies, public binds, UPnP or CORS.
use crate::{
    Context,
    ipc::web::{self, Access, Request},
};
use anyhow::{Result, bail, ensure};
use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::post,
};
use rand::Rng;
use rust_embed::Embed;
use serde_json::{Value, json};
use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use subtle::ConstantTimeEq;

#[derive(Embed)]
#[folder = "ui/web-next/"]
struct Site;

struct Session {
    ctx: Context,
    addr: SocketAddr,
    network: ipnet::Ipv4Net,
    key: String,
    revoked: AtomicBool,
    slots: Arc<tokio::sync::Semaphore>,
}
impl Session {
    fn accepts(&self, peer: SocketAddr, headers: &HeaderMap, auth: bool) -> bool {
        if self.revoked.load(Ordering::Acquire) {
            return false;
        }
        let std::net::IpAddr::V4(ip) = peer.ip() else {
            return false;
        };
        if !self.network.contains(&ip) || !(ip.is_private() || ip.is_loopback()) {
            return false;
        }
        let authority = self.addr.to_string();
        if headers.get(header::HOST).and_then(|v| v.to_str().ok()) != Some(authority.as_str()) {
            return false;
        }
        if !auth {
            return true;
        }
        if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
            != Some(format!("http://{authority}").as_str())
        {
            return false;
        }
        headers
            .get("x-chimera-token")
            .is_some_and(|v| v.as_bytes().ct_eq(self.key.as_bytes()).into())
    }
}
struct Live {
    session: Arc<Session>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Live {
    fn drop(&mut self) {
        self.session.revoked.store(true, Ordering::Release);
        self.task.abort();
    }
}
#[derive(Default)]
pub(crate) struct Server(parking_lot::Mutex<Option<Live>>);
fn interfaces() -> Result<Vec<ipnet::Ipv4Net>> {
    let mut list = vec![];
    for iface in if_addrs::get_if_addrs()? {
        if let if_addrs::IfAddr::V4(v) = iface.addr
            && v.ip.is_private()
            && v.netmask != Ipv4Addr::UNSPECIFIED
            && let Ok(net) = ipnet::Ipv4Net::with_netmask(v.ip, v.netmask)
            && !list.contains(&net)
        {
            list.push(net);
        }
    }
    list.sort_by_key(|net| net.addr());
    Ok(list)
}
impl Server {
    pub(crate) fn stop(&self) {
        self.0.lock().take();
    }
    pub(crate) async fn command(
        &self,
        ctx: &Context,
        action: &str,
        ip: Option<Ipv4Addr>,
    ) -> Result<Value> {
        if action == "stop" {
            self.stop();
        }
        let networks = interfaces()?;
        match action {
            "status" | "stop" => (),
            "start" => {
                let Some(net) = networks.iter().copied().find(|net| Some(net.addr()) == ip) else {
                    bail!("Select a LAN address")
                };
                let listener = tokio::net::TcpListener::bind((net.addr(), 0)).await?;
                let mut live = self.0.lock();
                ensure!(live.is_none(), "LAN already enabled");
                *live = Some(serve(ctx.clone(), listener, net)?);
            }
            _ => bail!("Invalid access command"),
        }
        let mut live = self.0.lock();
        if live
            .as_ref()
            .is_some_and(|s| s.task.is_finished() || !networks.contains(&s.session.network))
        {
            live.take();
        }
        Ok(
            json!({"addresses":networks.iter().map(|n|n.addr()).collect::<Vec<_>>(),
            "url":live.as_ref().map(|s|format!("http://{}/#pair={}",s.session.addr,s.session.key))}),
        )
    }
}
fn serve(ctx: Context, listener: tokio::net::TcpListener, network: ipnet::Ipv4Net) -> Result<Live> {
    let addr = listener.local_addr()?;
    ensure!(
        addr.ip() == network.addr()
            && (network.addr().is_private() || network.addr().is_loopback()),
        "Invalid bind address"
    );
    let mut key = [0u8; 32];
    rand::rng().fill_bytes(&mut key);
    let session = Arc::new(Session {
        ctx,
        addr,
        network,
        key: crate::hex(&key),
        revoked: AtomicBool::new(false),
        slots: Arc::new(tokio::sync::Semaphore::new(8)),
    });
    let router = Router::new()
        .route("/api", post(call))
        .fallback(asset)
        .layer(DefaultBodyLimit::max(2 << 20))
        .with_state(session.clone());
    let task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    Ok(Live { session, task })
}
async fn asset(
    State(s): State<Arc<Session>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    path: Uri,
) -> Response {
    if !s.accepts(peer, &headers, false) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let name = match path.path() {
        "/" => "index.html",
        v => v.trim_start_matches('/'),
    };
    if name.contains("..") || name.contains('\\') {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(file) = Site::get(name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let body = if name == "index.html" {
        String::from_utf8_lossy(&file.data)
            .replacen(
                "<head>",
                "<head><meta name=\"chimera-lan\" content=\"1\">",
                1,
            )
            .into_bytes()
    } else {
        file.data.into_owned()
    };
    ([(header::CONTENT_TYPE,mime_guess::from_path(name).first_raw().unwrap_or("application/octet-stream")),
      (header::CACHE_CONTROL,"no-store"),(header::REFERRER_POLICY,"no-referrer"),(header::X_CONTENT_TYPE_OPTIONS,"nosniff"),
      (header::CONTENT_SECURITY_POLICY,"default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self'; script-src 'self'; frame-ancestors 'none'; form-action 'none'; object-src 'none'; base-uri 'none'")], Body::from(body)).into_response()
}
async fn call(
    State(s): State<Arc<Session>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(request): Json<Request>,
) -> Response {
    if !s.accepts(peer, &headers, true) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(slot) = s.slots.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    match tokio::task::spawn_blocking(move || {
        let _slot = slot;
        if s.revoked.load(Ordering::Acquire) {
            return json!({"ok":false,"error":"Disconnected"});
        }
        web::reply(&s.ctx, request, Access::Control)
    })
    .await
    {
        Ok(value) => ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore]
    async fn mobile_browser() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ctx = Context::new(dir.path().into());
        std::fs::create_dir_all(&ctx.data)?;
        let addr = Ipv4Addr::LOCALHOST;
        let listener = tokio::net::TcpListener::bind((addr, 0)).await?;
        let live = serve(ctx, listener, ipnet::Ipv4Net::new(addr, 8)?)?;
        let link = format!("http://{}/#pair={}", live.session.addr, live.session.key);
        ensure!(
            std::process::Command::new("node")
                .env_remove("DISPLAY")
                .env_remove("WAYLAND_DISPLAY")
                .env("TEST_PAIR", link)
                .arg("frontend/tests/lan-browser.mjs")
                .status()?
                .success(),
            "browser test"
        );
        Ok(())
    }
    #[tokio::test]
    async fn assets_and_rpc_are_separate_and_revocation_is_immediate() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ctx = Context::new(dir.path().into());
        let addr = Ipv4Addr::LOCALHOST;
        let listener = tokio::net::TcpListener::bind((addr, 0)).await?;
        let live = serve(ctx, listener, ipnet::Ipv4Net::new(addr, 8)?)?;
        let session = live.session.clone();
        let base = format!("http://{}", session.addr);
        let client = reqwest::Client::builder().no_proxy().build()?;
        let page = client.get(&base).send().await?.text().await?;
        assert!(page.contains("chimera-lan") && !page.contains(&session.key));
        let rpc = |token: &str, origin: &str, method: &str| {
            client
                .post(format!("{base}/api"))
                .header("X-Chimera-Token", token)
                .header("Origin", origin)
                .json(&json!({"method":method,"args":[]}))
        };
        assert_eq!(rpc("wrong", &base, "app_info").send().await?.status(), 403);
        assert_eq!(
            rpc(&session.key, "http://example.org", "app_info")
                .send()
                .await?
                .status(),
            403
        );
        let data = rpc(&session.key, &base, "lang_get")
            .send()
            .await?
            .json::<Value>()
            .await?;
        assert_eq!(data["ok"], true);
        let denied = rpc(&session.key, &base, "app_elevate")
            .send()
            .await?
            .json::<Value>()
            .await?;
        assert_eq!(denied["ok"], false);
        drop(live);
        assert!(session.revoked.load(Ordering::Acquire));
        if let Ok(resp) = rpc(&session.key, &base, "lang_get").send().await {
            assert!(!resp.status().is_success())
        }
        Ok(())
    }
}
