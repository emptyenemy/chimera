//! Native MTProto relay. Based on Flowseal tg-ws-proxy (see LICENSE).
use super::{Config, Stats, cloud, tls};
use aes::Aes256;
use anyhow::{Context, Result, bail, ensure};
use ctr::{
    Ctr128BE,
    cipher::{KeyIvInit, StreamCipher},
};
use futures_util::{SinkExt, StreamExt};
use rand::{Rng, seq::SliceRandom};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, atomic::Ordering::Relaxed};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};
use tokio_rustls::{TlsConnector, rustls::pki_types::ServerName};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig},
};

type Cipher = Ctr128BE<Aes256>;
const MAX_PACKET: usize = (4 << 20) + 256;
const ABRIDGED: [u8; 4] = [0xef; 4];
const INTERMEDIATE: [u8; 4] = [0xee; 4];
const PADDED: [u8; 4] = [0xdd; 4];
const SEED_DOMAINS: &str = include_str!("cfproxy-domains.txt");
const DOMAIN_LIST: &str =
    "https://raw.githubusercontent.com/Flowseal/tg-ws-proxy/main/.github/cfproxy-domains.txt";

struct Keys {
    incoming: Cipher,
    outgoing: Cipher,
}
impl Keys {
    fn new(header: &[u8; 64], secret: Option<&[u8; 16]>) -> Self {
        let mut seed = [0; 48];
        seed.copy_from_slice(&header[8..56]);
        let derive = |buf: &[u8; 48]| {
            let key = if let Some(secret) = secret {
                Sha256::new()
                    .chain_update(&buf[..32])
                    .chain_update(secret)
                    .finalize()
            } else {
                <[u8; 32]>::try_from(&buf[..32])
                    .expect("32-byte key")
                    .into()
            };
            Cipher::new_from_slices(&key, &buf[32..]).expect("fixed key and IV lengths")
        };
        let incoming = derive(&seed);
        seed.reverse();
        let outgoing = derive(&seed);
        Self { incoming, outgoing }
    }
}

struct Handshake {
    keys: Keys,
    tag: [u8; 4],
    dc: u16,
    media: bool,
    test: bool,
}

impl Handshake {
    fn parse(mut header: [u8; 64], secret: &[u8; 16], force_test: bool) -> Result<Self> {
        let mut keys = Keys::new(&header, Some(secret));
        keys.incoming.apply_keystream(&mut header);
        let tag = header[56..60].try_into()?;
        ensure!(
            matches!(tag, ABRIDGED | INTERMEDIATE | PADDED),
            "Invalid MTProto handshake"
        );
        let index = i16::from_le_bytes(header[60..62].try_into()?);
        let mut dc = index.unsigned_abs();
        let test = force_test || dc >= 10000;
        if dc >= 10000 {
            dc -= 10000;
        }
        ensure!(dc > 0 && dc <= i16::MAX as u16, "Invalid Telegram DC");
        Ok(Self {
            keys,
            tag,
            dc,
            media: index < 0,
            test,
        })
    }

    fn relay_header(&self) -> ([u8; 64], Keys) {
        let mut header = [0; 64];
        loop {
            rand::rng().fill_bytes(&mut header);
            let first: &[u8; 4] = header[..4].try_into().unwrap();
            if header[0] != 0xef
                && header[4..8] != [0; 4]
                && !matches!(
                    first,
                    b"HEAD" | b"POST" | b"GET " | b"OPTI" | b"\x16\x03\x01\x02"
                )
                && *first != INTERMEDIATE
                && *first != PADDED
            {
                break;
            }
        }
        let mut keys = Keys::new(&header, None);
        let dc = self.dc as i16;
        let mut encrypted = header;
        encrypted[56..60].copy_from_slice(&self.tag);
        encrypted[60..62].copy_from_slice(&if self.media { -dc } else { dc }.to_le_bytes());
        keys.incoming.apply_keystream(&mut encrypted);
        header[56..].copy_from_slice(&encrypted[56..]);
        (header, keys)
    }

    fn target(&self) -> Option<&'static str> {
        match (self.test, self.dc) {
            (true, 1) => Some("149.154.175.10"),
            (true, 2) => Some("149.154.167.40"),
            (true, 3) => Some("149.154.175.117"),
            (false, 1) => Some("149.154.175.50"),
            (false, 2) => Some("149.154.167.51"),
            (false, 3) => Some("149.154.175.100"),
            (false, 4) => Some("149.154.167.91"),
            (false, 5) => Some("149.154.171.5"),
            (false, 203) => Some("91.105.192.100"),
            _ => None,
        }
    }
}

// One MTProto message per WS binary frame, even when TCP splits/coalesces packets.
async fn packet(
    reader: &mut (impl AsyncRead + Unpin),
    cipher: &mut Cipher,
    tag: [u8; 4],
) -> Result<Vec<u8>> {
    let mut prefix = [0; 4];
    let mut offset = if tag == ABRIDGED { 1 } else { 4 };
    reader.read_exact(&mut prefix[..offset]).await?;
    cipher.apply_keystream(&mut prefix[..offset]);
    let size = if tag == ABRIDGED {
        if prefix[0] & 0x7f == 127 {
            reader.read_exact(&mut prefix[1..]).await?;
            cipher.apply_keystream(&mut prefix[1..]);
            offset = 4;
            ((u32::from_le_bytes(prefix) >> 8) * 4) as usize
        } else {
            (prefix[0] & 0x7f) as usize * 4
        }
    } else {
        (u32::from_le_bytes(prefix) & 0x7fff_ffff) as usize
    };
    ensure!(
        (1..=MAX_PACKET).contains(&size),
        "Invalid MTProto packet length"
    );
    let mut data = vec![0; size + offset];
    data[..offset].copy_from_slice(&prefix[..offset]);
    reader.read_exact(&mut data[offset..]).await?;
    cipher.apply_keystream(&mut data[offset..]);
    Ok(data)
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}
type Socket = WebSocketStream<Box<dyn Stream>>;

static CONNECTOR: LazyLock<TlsConnector> =
    LazyLock::new(|| TlsConnector::from(Arc::new(super::tls_config())));

async fn ws_connect(host: &str, domain: &str, path: &str, secure: bool) -> Result<Socket> {
    timeout(Duration::from_secs(5), async {
        let stream = TcpStream::connect((host, if secure { 443 } else { 80 })).await?;
        stream.set_nodelay(true)?;
        let socket: Box<dyn Stream> = if secure {
            let name = ServerName::try_from(domain.to_owned())?;
            Box::new(CONNECTOR.connect(name, stream).await?)
        } else {
            Box::new(stream)
        };
        let scheme = if secure { "wss" } else { "ws" };
        let mut request = format!("{scheme}://{domain}{path}").into_client_request()?;
        request.headers_mut().insert(
            http::header::SEC_WEBSOCKET_PROTOCOL,
            http::HeaderValue::from_static("binary"),
        );
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_PACKET + 4))
            .max_frame_size(Some(MAX_PACKET + 4));
        let (ws, _) = client_async_with_config(request, socket, Some(config)).await?;
        Ok(ws)
    })
    .await?
}

async fn websocket(
    mut client: impl Stream,
    mut socket: Socket,
    mut h: Handshake,
    stats: &Stats,
) -> Result<()> {
    let (header, mut peer) = h.relay_header();
    socket.send(Message::binary(header.to_vec())).await?;
    let (mut reader, mut writer) = tokio::io::split(&mut client);
    let (mut sender, mut receiver) = socket.split();
    let up = async {
        loop {
            let mut data = packet(&mut reader, &mut h.keys.incoming, h.tag).await?;
            peer.incoming.apply_keystream(&mut data);
            let n = data.len();
            sender.send(Message::binary(data)).await?;
            stats.up.fetch_add(n as u64, Relaxed);
        }
    };
    let down = async {
        while let Some(frame) = receiver.next().await {
            match frame? {
                Message::Binary(bytes) => {
                    let mut data = bytes.to_vec();
                    peer.outgoing.apply_keystream(&mut data);
                    h.keys.outgoing.apply_keystream(&mut data);
                    writer.write_all(&data).await?;
                    writer.flush().await?;
                    stats.down.fetch_add(data.len() as u64, Relaxed);
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        Ok(())
    };
    tokio::select! {r=up=>r,r=down=>r}
}

async fn copy(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    mut a: Cipher,
    mut b: Cipher,
    stats: &std::sync::atomic::AtomicU64,
) -> Result<()> {
    let mut buf = vec![0; 65536];
    loop {
        let n = from.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        a.apply_keystream(&mut buf[..n]);
        b.apply_keystream(&mut buf[..n]);
        to.write_all(&buf[..n]).await?;
        to.flush().await?;
        stats.fetch_add(n as u64, Relaxed);
    }
    Ok(())
}

async fn tcp(
    client: impl Stream,
    mut peer: impl Stream,
    h: Handshake,
    stats: &Stats,
) -> Result<()> {
    let (header, keys) = h.relay_header();
    peer.write_all(&header).await?;
    peer.flush().await?;
    let (cr, cw) = tokio::io::split(client);
    let (pr, pw) = tokio::io::split(peer);
    tokio::select! {
        result=copy(cr,pw,h.keys.incoming,keys.incoming,&stats.up)=>result,
        result=copy(pr,cw,keys.outgoing,h.keys.outgoing,&stats.down)=>result,
    }
}

// Upstream publishes its fallback list in a compact rotational encoding.
fn domain_pool(text: &str) -> Vec<String> {
    let mut pool = vec![];
    for line in text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
    {
        let name = match line.strip_suffix(".com") {
            Some(raw) if raw.bytes().all(|b| b.is_ascii_lowercase()) => {
                let shift = (raw.len() % 26) as u8;
                let prefix: String = raw
                    .bytes()
                    .map(|b| char::from(b'a' + (b - b'a' + 26 - shift) % 26))
                    .collect();
                format!("{prefix}.co.uk")
            }
            _ => line.to_owned(),
        };
        if let Some(domain) = super::domain(&name)
            && !pool.contains(&domain)
        {
            pool.push(domain);
        }
        if pool.len() == 64 {
            break;
        }
    }
    pool
}

async fn fetch_domains(client: &reqwest::Client) -> Result<Vec<String>> {
    let mut resp = client.get(DOMAIN_LIST).send().await?.error_for_status()?;
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        ensure!(
            body.len() + chunk.len() <= 16 * 1024,
            "Oversized fallback domain list"
        );
        body.extend_from_slice(&chunk);
    }
    let pool = domain_pool(std::str::from_utf8(&body)?);
    ensure!(pool.len() >= 3, "Incomplete fallback domain list");
    Ok(pool)
}

async fn refresh(tx: watch::Sender<Vec<String>>) {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return;
    };
    loop {
        if let Ok(pool) = fetch_domains(&client).await
            && tx.send(pool).is_err()
        {
            break;
        }
        sleep(Duration::from_secs(3600)).await;
    }
}

/// Timeouts are local to the transport. A 429 applies to the whole worker.
#[derive(Default)]
struct RetryAfter(
    parking_lot::Mutex<std::collections::HashMap<(String, bool), tokio::time::Instant>>,
);
impl RetryAfter {
    fn ready(&self, domain: &str, secure: bool) -> bool {
        let now = tokio::time::Instant::now();
        self.0
            .lock()
            .get(&(domain.to_owned(), secure))
            .is_none_or(|t| *t <= now)
    }
    fn pause(&self, domain: &str, secure: bool, limited: bool) {
        let now = tokio::time::Instant::now();
        let mut deadlines = self.0.lock();
        deadlines.retain(|_, until| *until > now);
        let until = now + Duration::from_secs(30);
        deadlines.insert((domain.to_owned(), secure), until);
        if limited {
            deadlines.insert((domain.to_owned(), !secure), until);
        }
    }
}

struct Server {
    retry: RetryAfter,
    config: Config,
    key: [u8; 16],
    stats: Arc<Stats>,
    pool: cloud::Pool,
    domains: watch::Receiver<Vec<String>>,
}

enum Route {
    Ws(Box<Socket>, bool),
    H2(cloud::Channel),
    Tcp(TcpStream),
}

impl Server {
    async fn cloud_socket(&self, domain: &str, path: &str) -> Option<Socket> {
        // HTTP is explicitly opt-in. A certificate error must never cause a downgrade.
        let primary = !self.config.disable_secure;
        let allow_http = primary && self.config.cfproxy_http_fallback;
        for secure in [primary, false]
            .into_iter()
            .take(if allow_http { 2 } else { 1 })
        {
            if !self.retry.ready(domain, secure) {
                continue;
            }
            match ws_connect(domain, domain, path, secure).await {
                Ok(socket) => return Some(socket),
                Err(e)
                    if e.is::<tokio::time::error::Elapsed>()
                        || e.downcast_ref::<std::io::Error>()
                            .is_some_and(|io| io.kind() == std::io::ErrorKind::TimedOut) =>
                {
                    self.retry.pause(domain, secure, false);
                }
                Err(e) => {
                    if let Some(tokio_tungstenite::tungstenite::Error::Http(response)) =
                        e.downcast_ref()
                        && response.status().as_u16() == 429
                    {
                        self.retry.pause(domain, secure, true);
                    }
                    break;
                }
            }
        }
        None
    }

    async fn ws_or_media(&self, h: &Handshake) -> Option<Route> {
        let cfg = &self.config;
        if let Some(ip) = cfg.dc_redirects.get(&h.dc) {
            let path = if h.test { "/apiws_test" } else { "/apiws" };
            let dc = if h.dc == 203 { 2 } else { h.dc };
            let suffixes: &[&str] = if h.media { &["-1", ""] } else { &[""] };
            for suffix in suffixes {
                let domain = format!("kws{dc}{suffix}.web.telegram.org");
                if let Ok(ws) = ws_connect(&ip.to_string(), &domain, path, true).await {
                    return Some(Route::Ws(Box::new(ws), false));
                }
            }
        }
        let target = h.target();
        if let Some(target) = target
            && !cfg.cfproxy_worker_domains.is_empty()
        {
            let path = format!("/apiws?dst={target}&dc={}", h.dc);
            for domain in &cfg.cfproxy_worker_domains {
                if let Some(ws) = self.cloud_socket(domain, &path).await {
                    return Some(Route::Ws(Box::new(ws), true));
                }
            }
        }
        if !h.test && cfg.fallback_cfproxy {
            let mut pool = self.domains.borrow().clone();
            pool.shuffle(&mut rand::rng());
            if h.media && !cfg.disable_secure && cfg.cfproxy_h2_media {
                let ready = pool
                    .iter()
                    .filter(|base| self.retry.ready(&format!("kws{}.{base}", h.dc), true))
                    .cloned()
                    .collect::<Vec<_>>();
                if let Some(channel) = self.pool.open(h.dc, &ready).await {
                    return Some(Route::H2(channel));
                }
            }
            for base in pool.iter().take(3) {
                let domain = format!("kws{}.{base}", h.dc);
                if let Some(ws) = self.cloud_socket(&domain, "/apiws").await {
                    return Some(Route::Ws(Box::new(ws), true));
                }
            }
        }
        None
    }

    async fn route(&self, h: &Handshake) -> Result<Route> {
        // Keep time for direct TCP even when every intermediary times out.
        if let Ok(Some(route)) = timeout(Duration::from_secs(25), self.ws_or_media(h)).await {
            return Ok(route);
        }
        let Some(target) = h.target() else {
            bail!("Unknown Telegram DC")
        };
        let stream = TcpStream::connect((target, 443)).await?;
        stream.set_nodelay(true)?;
        Ok(Route::Tcp(stream))
    }

    async fn client(&self, mut socket: TcpStream) -> Result<()> {
        self.stats.total.fetch_add(1, Relaxed);
        socket.set_nodelay(true)?;
        let (client, h) = timeout(Duration::from_secs(15), async {
            if self.config.proxy_protocol {
                proxy_header(&mut socket).await?;
            }
            let mut client = tls::accept(socket, &self.key, &self.config.fake_tls_domain)
                .await?
                .context("Invalid Telegram client")?;
            let mut header = [0; 64];
            client.read_exact(&mut header).await?;
            let h = Handshake::parse(header, &self.key, self.config.force_test_dc)?;
            Ok::<_, anyhow::Error>((client, h))
        })
        .await??;
        let stats = &self.stats;
        match timeout(Duration::from_secs(35), self.route(&h)).await?? {
            Route::Ws(socket, cf) => {
                if cf {
                    stats.cfproxy.fetch_add(1, Relaxed);
                } else {
                    stats.ws.fetch_add(1, Relaxed);
                }
                websocket(client, *socket, h, stats).await
            }
            Route::H2(channel) => {
                stats.h2.fetch_add(1, Relaxed);
                stats.cfproxy.fetch_add(1, Relaxed);
                channel
                    .bridge(client, h.tag, h.keys.incoming, h.keys.outgoing, stats)
                    .await
            }
            Route::Tcp(peer) => {
                stats.tcp_fallback.fetch_add(1, Relaxed);
                tcp(client, peer, h, stats).await
            }
        }
    }
}

async fn proxy_header(socket: &mut (impl AsyncRead + Unpin)) -> Result<()> {
    let mut line = Vec::with_capacity(108);
    for _ in 0..108 {
        line.push(socket.read_u8().await?);
        if line.ends_with(b"\r\n") && line.starts_with(b"PROXY ") {
            return Ok(());
        }
    }
    bail!("Invalid PROXY header")
}

fn fresh_log(path: &std::path::Path) -> Option<std::fs::File> {
    let parent = path.parent()?;
    if parent.is_symlink() || path.is_symlink() {
        return None;
    }
    std::fs::create_dir_all(parent).ok()?;
    // Replace the directory entry atomically instead of truncating a linked file.
    tempfile::NamedTempFile::new_in(parent)
        .ok()?
        .persist(path)
        .ok()
}

pub(super) async fn serve(
    listener: TcpListener,
    mut stop: oneshot::Receiver<()>,
    config: Config,
    key: [u8; 16],
    stats: Arc<Stats>,
    path: PathBuf,
) {
    let mut log = fresh_log(&path);
    let mut note = |text: &str| {
        if let Some(file) = &mut log {
            let _ = writeln!(
                file,
                "{} {text}",
                jiff::ZonedDateTime::now().strftime("%H:%M:%S")
            );
        }
    };
    note("INFO Telegram proxy listening");
    let automatic =
        config.fallback_cfproxy && !config.force_test_dc && config.cfproxy_user_domains.is_empty();
    let (tx, domains) = watch::channel(if automatic {
        domain_pool(SEED_DOMAINS)
    } else {
        config.cfproxy_user_domains.clone()
    });
    if automatic {
        tokio::spawn(refresh(tx));
    }
    let server = Arc::new(Server {
        retry: RetryAfter::default(),
        config,
        key,
        stats: stats.clone(),
        domains,
        pool: cloud::Pool::default(),
    });
    let mut clients = JoinSet::<Result<()>>::new();
    let mut last_warning = None;
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => break,
            result = clients.join_next(), if !clients.is_empty() => {
                stats.active.fetch_sub(1, Relaxed);
                match result {
                    Some(Ok(Ok(()))) => {},
                    Some(Ok(Err(e))) if e.downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::UnexpectedEof) => {},
                    _ if last_warning.is_none_or(|t: std::time::Instant| t.elapsed() >= Duration::from_secs(5)) => {
                        note("WARN Telegram client disconnected during handshake or transfer");
                        last_warning = Some(std::time::Instant::now());
                    },
                    _ => {},
                }
            },
            next = listener.accept(), if clients.len() < 256 => match next {
                Ok((socket, _)) => {
                    let s = server.clone();
                    stats.active.fetch_add(1, Relaxed);
                    clients.spawn(async move { s.client(socket).await });
                },
                Err(_) => {
                    note("WARN Accept failed");
                    sleep(Duration::from_millis(100)).await;
                }
            },
        }
    }
    clients.shutdown().await;
    drop(server);
    stats.active.store(0, Relaxed);
    note("INFO Telegram proxy stopped");
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;
    use tokio_tungstenite::tungstenite::protocol::Role;

    #[test]
    fn new_log_never_truncates_other_files() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let original = tmp.path().join("original.txt");
        std::fs::write(&original, "keep me")?;
        let log = tmp.path().join("tg.log");
        std::fs::hard_link(&original, &log)?;
        let mut f = fresh_log(&log).unwrap();
        writeln!(f, "start")?;
        drop(f);
        assert_eq!(std::fs::read_to_string(original)?, "keep me");
        assert_eq!(std::fs::read_to_string(log)?, "start\n");
        Ok(())
    }

    fn client_header(tag: [u8; 4], index: i16) -> ([u8; 64], Keys) {
        let mut raw = [0x31; 64];
        let mut keys = Keys::new(&raw, Some(&[42; 16]));
        let mut body = raw;
        body[56..60].copy_from_slice(&tag);
        body[60..62].copy_from_slice(&index.to_le_bytes());
        keys.incoming.apply_keystream(&mut body);
        raw[56..].copy_from_slice(&body[56..]);
        (raw, keys)
    }

    #[test]
    fn handshake_validates_destination_and_secret() -> Result<()> {
        for tag in [ABRIDGED, INTERMEDIATE, PADDED] {
            let (raw, _) = client_header(tag, -10002);
            let accepted = Handshake::parse(raw, &[42; 16], false)?;
            assert!(accepted.media && accepted.test);
            assert_eq!(accepted.dc, 2);
            assert_eq!(accepted.tag, tag);
            assert_eq!(accepted.target(), Some("149.154.167.40"));
            assert!(Handshake::parse(raw, &[0; 16], false).is_err());
            let (mut output, _) = accepted.relay_header();
            Keys::new(&output, None)
                .incoming
                .apply_keystream(&mut output);
            assert_eq!(output[56..60], tag);
            assert_eq!(output[60..62], (-2i16).to_le_bytes());
        }
        let (raw, _) = client_header([13; 4], 2);
        assert!(Handshake::parse(raw, &[42; 16], false).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn encrypted_packet_boundaries_and_limits() -> Result<()> {
        for (tag, plain) in [
            (ABRIDGED, vec![0x81, 1, 2, 3, 4]),
            (ABRIDGED, vec![0xff, 1, 0, 0, 5, 6, 7, 8]),
            (INTERMEDIATE, vec![4, 0, 0, 128, 9, 10, 11, 12]),
            (PADDED, vec![5, 0, 0, 0, 1, 2, 3, 4, 5]),
        ] {
            let mut wire = plain.repeat(2);
            let (raw, mut sender) = client_header(tag, 1);
            sender.incoming.apply_keystream(&mut wire);
            let mut decipher = Handshake::parse(raw, &[42; 16], false)?.keys.incoming;
            let mut bytes = wire.as_slice();
            for _ in 0..2 {
                let frame = packet(&mut bytes, &mut decipher, tag).await?;
                assert_eq!(frame, plain);
            }
            assert!(bytes.is_empty());
        }
        let (raw, mut keys) = client_header(PADDED, 2);
        let mut data = [255; 4];
        keys.incoming.apply_keystream(&mut data);
        let mut decipher = Handshake::parse(raw, &[42; 16], false)?.keys.incoming;
        let err = packet(&mut &data[..], &mut decipher, PADDED)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("length"));
        Ok(())
    }

    #[tokio::test]
    async fn both_relay_transports_roundtrip_in_memory() -> Result<()> {
        for ws in [false, true] {
            let (mut phone, client) = duplex(128);
            let (peer, server) = duplex(128);
            let (header, mut keys) = client_header(ABRIDGED, 2);
            let h = Handshake::parse(header, &[42; 16], false)?;
            let stats = Stats::default();
            let bridge = async {
                if ws {
                    let socket = Socket::from_raw_socket(Box::new(peer), Role::Client, None).await;
                    websocket(client, socket, h, &stats).await
                } else {
                    tcp(client, peer, h, &stats).await
                }
            };
            let test = async {
                let mut packet = [1, 21, 22, 23, 24];
                keys.incoming.apply_keystream(&mut packet);
                phone.write_all(&packet).await?;
                if ws {
                    let mut server =
                        WebSocketStream::from_raw_socket(server, Role::Server, None).await;
                    let raw: [u8; 64] = server
                        .next()
                        .await
                        .unwrap()?
                        .into_data()
                        .as_ref()
                        .try_into()?;
                    let mut server_keys = Keys::new(&raw, None);
                    server_keys.incoming.apply_keystream(&mut [0; 64]);
                    let mut p = server.next().await.unwrap()?.into_data().to_vec();
                    server_keys.incoming.apply_keystream(&mut p);
                    assert_eq!(p, [1, 21, 22, 23, 24]);
                    server_keys.outgoing.apply_keystream(&mut p);
                    server.send(Message::binary(p)).await?;
                } else {
                    let mut server = server;
                    let mut raw = [0; 64];
                    server.read_exact(&mut raw).await?;
                    let mut server_keys = Keys::new(&raw, None);
                    server_keys.incoming.apply_keystream(&mut [0; 64]);
                    let mut p = [0; 5];
                    server.read_exact(&mut p).await?;
                    server_keys.incoming.apply_keystream(&mut p);
                    assert_eq!(p, [1, 21, 22, 23, 24]);
                    server_keys.outgoing.apply_keystream(&mut p);
                    server.write_all(&p).await?;
                }
                let mut response = [0; 5];
                phone.read_exact(&mut response).await?;
                keys.outgoing.apply_keystream(&mut response);
                assert_eq!(response, [1, 21, 22, 23, 24]);
                Ok::<_, anyhow::Error>(())
            };
            let (_, result) =
                timeout(Duration::from_secs(2), async { tokio::join!(bridge, test) }).await?;
            result?;
            assert_eq!(stats.up.load(Relaxed), 5);
            assert_eq!(stats.down.load(Relaxed), 5);
        }
        Ok(())
    }

    #[tokio::test]
    async fn proxy_header_is_bounded_and_preserves_binary_tail() -> Result<()> {
        let mut input = &b"PROXY TCP4 127.0.0.1 127.0.0.1 123 456\r\n\xff"[..];
        proxy_header(&mut input).await?;
        assert_eq!(input, [0xff]);
        assert!(proxy_header(&mut &[0; 109][..]).await.is_err());
        assert_eq!(domain_pool(SEED_DOMAINS).len(), 20);
        assert!(domain_pool("# comment\n\nbad\n").is_empty());
        Ok(())
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;
    #[test]
    fn separate_timeout_but_shared_rate_limit() {
        let retry = RetryAfter::default();
        retry.pause("a.example", true, false);
        assert!(!retry.ready("a.example", true));
        assert!(retry.ready("a.example", false));
        retry.pause("b.example", false, true);
        assert!(!retry.ready("b.example", true));
        assert!(!retry.ready("b.example", false));
        assert!(retry.ready("c.example", true));
        assert!(!Config::default().cfproxy_http_fallback);
    }
}
