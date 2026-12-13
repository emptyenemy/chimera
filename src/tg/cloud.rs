//! Media fallback. One authenticated HTTP/2 connection per origin, with a
//! separate set of in-flight MTProto requests for each local client.
//! Adapted from Flowseal tg-ws-proxy (see LICENSE in this directory).

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use ctr::cipher::StreamCipher;
use futures_util::{FutureExt, StreamExt, future::BoxFuture, stream};
use http::{Request, Uri, header};
use rand::Rng;
use std::{
    collections::{HashMap, VecDeque},
    future::poll_fn,
    io::ErrorKind,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicUsize, Ordering},
    },
    task::Poll,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    sync::{Mutex, OwnedSemaphorePermit, Semaphore, watch},
    task::JoinHandle,
    time::{Instant, timeout, timeout_at},
};
use tokio_rustls::{TlsConnector, rustls::pki_types::ServerName};

type Cipher = ctr::Ctr128BE<aes::Aes256>;
const ABRIDGED: [u8; 4] = [0xef; 4];
const PADDED: [u8; 4] = [0xdd; 4];
const MAX_PACKET: usize = 4 << 20;
const LANE_BYTES: usize = 32 << 20;
const CHANNEL_BYTES: usize = 8 << 20;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(65);
const COOLDOWN: Duration = Duration::from_secs(30);

async fn packet(
    reader: &mut (impl AsyncRead + Unpin),
    cipher: &mut Cipher,
    tag: [u8; 4],
) -> Result<Bytes> {
    let mut prefix = [0; 4];
    // Quick-ack bits are transport flags, not part of an HTTP payload.
    let len = if tag == ABRIDGED {
        reader.read_exact(&mut prefix[..1]).await?;
        cipher.apply_keystream(&mut prefix[..1]);
        let words = prefix[0] & 0x7f;
        if words == 0x7f {
            reader.read_exact(&mut prefix[..3]).await?;
            cipher.apply_keystream(&mut prefix[..3]);
            u32::from_le_bytes(prefix) as usize * 4
        } else {
            words as usize * 4
        }
    } else {
        reader.read_exact(&mut prefix).await?;
        cipher.apply_keystream(&mut prefix);
        (u32::from_le_bytes(prefix) & 0x7fff_ffff) as usize
    };
    let padding = if tag == PADDED { 256 } else { 0 };
    ensure!(
        (24..=MAX_PACKET + padding).contains(&len),
        "invalid MTProto length"
    );
    let mut body = vec![0; len];
    reader.read_exact(&mut body).await?;
    cipher.apply_keystream(&mut body);
    if tag == PADDED {
        let n = if body[..8] == [0; 8] {
            // Unencrypted packets have a message length field. Mobile clients
            // can append up to 256 additional bytes outside that message.
            let size = u32::from_le_bytes(body[16..20].try_into()?) as usize;
            ensure!(
                (4..=len - 20).contains(&size) && len - 20 - size <= 256,
                "invalid MTProto padding"
            );
            20 + size
        } else {
            24 + ((len - 24) / 16) * 16
        };
        body.truncate(n);
    }
    ensure!(
        body.len().is_multiple_of(4) && body.len() <= MAX_PACKET,
        "invalid MTProto packet"
    );
    Ok(body.into())
}

fn encode(body: &[u8], tag: [u8; 4]) -> Result<Vec<u8>> {
    ensure!(
        !body.is_empty() && body.len().is_multiple_of(4) && body.len() <= MAX_PACKET,
        "invalid MTProto reply"
    );
    let mut data = Vec::with_capacity(body.len() + 7);
    let pad = if tag == PADDED {
        usize::from(rand::random::<u8>() % 4)
    } else {
        0
    };
    if tag == ABRIDGED {
        let words = body.len() / 4;
        if words < 127 {
            data.push(words as u8);
        } else {
            data.push(127);
            data.extend_from_slice(&(words as u32).to_le_bytes()[..3]);
        }
    } else {
        data.extend_from_slice(&((body.len() + pad) as u32).to_le_bytes());
    }
    data.extend_from_slice(body);
    if pad != 0 {
        let offset = data.len();
        data.resize(offset + pad, 0);
        rand::rng().fill_bytes(&mut data[offset..]);
    }
    Ok(data)
}

static TLS: LazyLock<TlsConnector> = LazyLock::new(|| {
    let mut config = super::tls_config();
    config.alpn_protocols = vec![b"h2".to_vec()];
    TlsConnector::from(Arc::new(config))
});

// Keep the successful domain for the next client of the same DC. A
// replacement domain list cannot route new clients to a removed origin.
#[derive(Default)]
struct Dc {
    active: Option<(String, Arc<Lane>)>,
    retry: HashMap<String, Instant>,
    setup_retry: Option<Instant>,
}

#[derive(Default, Clone)]
pub(super) struct Pool(Arc<[Mutex<Dc>; 6]>);

impl Pool {
    pub(super) async fn open(&self, dc: u16, domains: &[String]) -> Option<Channel> {
        let index = match dc {
            1..=5 => usize::from(dc) - 1,
            203 => 5,
            _ => return None,
        };
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut state = timeout_at(deadline, self.0[index].lock()).await.ok()?;
        let now = Instant::now();
        if state.setup_retry.is_some_and(|t| t > now) {
            return None;
        }
        state.retry.retain(|d, t| *t > now && domains.contains(d));
        if let Some((domain, lane)) = state.active.take()
            && domains.contains(&domain)
        {
            let failure = *lane.failed.borrow();
            if let Some(t) = failure {
                if t + COOLDOWN > now {
                    state.retry.insert(domain, t + COOLDOWN);
                }
            } else if !lane.driver.is_finished() {
                state.active = Some((domain, lane.clone()));
                return Some(Channel(lane));
            }
        }
        for domain in domains {
            if state.retry.contains_key(domain) {
                continue;
            }
            let host = format!("kws{dc}.{domain}");
            match timeout_at(deadline, Lane::connect(host)).await {
                Ok(Ok(lane)) => {
                    let lane = Arc::new(lane);
                    state.active = Some((domain.clone(), lane.clone()));
                    return Some(Channel(lane));
                }
                Ok(Err(_)) => {
                    state
                        .retry
                        .insert(domain.clone(), Instant::now() + COOLDOWN);
                }
                Err(_) => {
                    state.setup_retry = Some(Instant::now() + COOLDOWN);
                    return None;
                }
            }
        }
        None
    }
}

struct Lane {
    uri: Uri,
    sender: h2::client::SendRequest<Bytes>,
    driver: JoinHandle<Result<(), h2::Error>>,
    failed: watch::Sender<Option<Instant>>,
    slots: Semaphore,
    waiting: AtomicUsize,
    uploads: Semaphore,
    downloads: Arc<Semaphore>,
}

impl Drop for Lane {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

enum Reply {
    Transport(i32),
    Data {
        body: Vec<u8>,
        _budget: OwnedSemaphorePermit,
    },
}

#[derive(Clone, Copy, Default)]
enum Phase {
    #[default]
    Queued,
    Upload,
    Sent(Instant),
    Receiving,
}

// Includes reservations waiting for either a request slot or a byte
// allowance. A cancelled request must not leave the lane under pressure.
struct Waiting<'a>(&'a AtomicUsize);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Lane {
    async fn connect(host: String) -> Result<Self> {
        let name = ServerName::try_from(host.clone())?;
        let tcp = TcpStream::connect((host.as_str(), 443)).await?;
        tcp.set_nodelay(true)?;
        let tls = TLS.connect(name, tcp).await?;
        ensure!(
            tls.get_ref().1.alpn_protocol() == Some(b"h2"),
            "HTTP/2 not negotiated"
        );
        Self::handshake(tls, format!("https://{host}/api").parse()?).await
    }

    async fn handshake<S>(stream: S, uri: Uri) -> Result<Self>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (sender, connection) = h2::client::Builder::new()
            .enable_push(false)
            .initial_window_size(256 * 1024)
            .initial_connection_window_size(4 * 1024 * 1024)
            .max_header_list_size(32 * 1024)
            .handshake(stream)
            .await?;
        let lane = Self {
            uri,
            sender,
            driver: tokio::spawn(connection),
            failed: watch::channel(None).0,
            slots: Semaphore::new(64),
            waiting: AtomicUsize::new(0),
            uploads: Semaphore::new(LANE_BYTES),
            downloads: Arc::new(Semaphore::new(LANE_BYTES)),
        };
        let request = Request::head(lane.uri.clone())
            .version(http::Version::HTTP_2)
            .body(())?;
        let (response, _) = lane
            .sender
            .clone()
            .ready()
            .await?
            .send_request(request, true)?;
        let status = response.await?.status();
        ensure!(
            status.is_success() || matches!(status.as_u16(), 405 | 501),
            "HTTP/2 preflight failed"
        );
        Ok(lane)
    }

    async fn send(&self, mut body: Bytes, phase: watch::Sender<Phase>) -> Result<Reply> {
        self.waiting.fetch_add(1, Ordering::Relaxed);
        let waiting = Waiting(&self.waiting);
        let _slot = self.slots.acquire().await?;
        let _bytes = self.uploads.acquire_many(body.len() as u32).await?;
        drop(waiting);
        phase.send_replace(Phase::Upload);
        let req = Request::post(self.uri.clone())
            .version(http::Version::HTTP_2)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::ACCEPT_ENCODING, "identity")
            .header(header::CONTENT_LENGTH, body.len())
            .body(())?;
        let (response, mut stream) = self
            .sender
            .clone()
            .ready()
            .await?
            .send_request(req, false)?;
        while !body.is_empty() {
            stream.reserve_capacity(body.len().min(64 * 1024));
            while stream.capacity() == 0 {
                poll_fn(|cx| stream.poll_capacity(cx))
                    .await
                    .context("HTTP/2 stream closed")??;
            }
            let n = stream.capacity().min(body.len());
            stream.send_data(body.split_to(n), body.is_empty())?;
        }
        phase.send_replace(Phase::Sent(Instant::now()));
        let response = response.await?;
        phase.send_replace(Phase::Receiving);
        match response.status().as_u16() {
            403 | 404 | 429 | 444 => {
                if response.status().as_u16() == 429 {
                    self.failed.send_replace(Some(Instant::now()));
                }
                return Ok(Reply::Transport(-i32::from(response.status().as_u16())));
            }
            200 => {}
            status => anyhow::bail!("HTTP/2 status {status}"),
        }
        let headers = response.headers();
        if let Some(content_type) = headers.get(header::CONTENT_TYPE) {
            ensure!(
                !content_type
                    .to_str()?
                    .to_ascii_lowercase()
                    .contains("text/html"),
                "unexpected HTML"
            );
        }
        if let Some(encoding) = headers.get(header::CONTENT_ENCODING) {
            ensure!(
                encoding.to_str()?.eq_ignore_ascii_case("identity"),
                "unexpected content encoding"
            );
        }
        let len = headers
            .get(header::CONTENT_LENGTH)
            .map(|v| -> Result<usize> { Ok(v.to_str()?.parse()?) })
            .transpose()?;
        ensure!(
            len.is_none_or(|n| n <= MAX_PACKET),
            "oversized HTTP/2 response"
        );
        let mut content = Vec::new();
        let mut budget = self.downloads.clone().try_acquire_many_owned(0)?;
        let mut stream = response.into_body();
        while let Some(chunk) = stream.data().await {
            let chunk = chunk?;
            ensure!(
                content.len() + chunk.len() <= MAX_PACKET,
                "oversized HTTP/2 data"
            );
            budget.merge(
                self.downloads
                    .clone()
                    .try_acquire_many_owned(chunk.len() as u32)?,
            );
            content.extend_from_slice(&chunk);
            stream.flow_control().release_capacity(chunk.len())?;
        }
        ensure!(
            len.is_none_or(|n| n == content.len()) && content.len().is_multiple_of(4),
            "invalid HTTP/2 body"
        );
        if content.len() == 4 {
            let code = i32::from_le_bytes(content[..].try_into()?);
            if code < 0 {
                return Ok(Reply::Transport(code));
            }
        }
        Ok(Reply::Data {
            body: content,
            _budget: budget,
        })
    }

    async fn post(&self, body: Bytes, phase: watch::Sender<Phase>) -> Result<Reply> {
        let result = timeout(REQUEST_TIMEOUT, self.send(body, phase))
            .await
            .map_err(anyhow::Error::from)
            .and_then(|r| r);
        if let Err(e) = &result
            && !e.is::<tokio::sync::TryAcquireError>()
        {
            self.failed.send_replace(Some(Instant::now()));
        }
        result
    }
}

// A media response can arrive on a later HTTP poll. Keep a small window
// of encrypted requests with the same auth key. Never replay a handshake.
struct Saved {
    body: Bytes,
    created: Instant,
    last_probe: Option<Instant>,
    attempts: u8,
    retired: bool,
    reply_id: Option<Vec<u8>>,
}

struct RequestState<'a> {
    body: Bytes,
    probe: bool,
    phase: watch::Receiver<Phase>,
    future: BoxFuture<'a, Result<Reply>>,
}

impl RequestState<'_> {
    fn waiting(&self, now: Instant, seconds: u64) -> bool {
        matches!(*self.phase.borrow(), Phase::Sent(sent) if now.duration_since(sent)>=Duration::from_secs(seconds))
    }
}

#[derive(Default)]
struct Queue<'a> {
    requests: Vec<RequestState<'a>>,
    history: VecDeque<Saved>,
    progress: Option<Instant>,
}

impl<'a> Queue<'a> {
    fn room(&self, bytes: usize) -> bool {
        self.requests.len() < 8
            && self.requests.iter().map(|r| r.body.len()).sum::<usize>() + bytes <= CHANNEL_BYTES
    }

    fn remember(&mut self, body: &Bytes, now: Instant) {
        if body[..8] == [0; 8] {
            return;
        }
        if self
            .history
            .front()
            .is_some_and(|s| s.body[..8] != body[..8])
        {
            self.history.clear();
        }
        if body.len() > 65536 || self.history.iter().any(|s| s.body == *body) {
            return;
        }
        self.history.push_back(Saved {
            body: body.clone(),
            created: now,
            last_probe: None,
            attempts: 0,
            retired: false,
            reply_id: None,
        });
        while self.history.len() > 16
            || self.history.iter().map(|s| s.body.len()).sum::<usize>() > 65536
        {
            let victim = self
                .history
                .iter()
                .position(|s| !s.retired && !self.requests.iter().any(|r| r.body == s.body))
                .unwrap_or(0);
            self.history.remove(victim);
        }
    }

    fn start(&mut self, lane: &'a Lane, body: Bytes, probe: bool, stats: &super::Stats) {
        stats.up.fetch_add(body.len() as u64, Ordering::Relaxed);
        if !probe {
            self.remember(&body, Instant::now());
        }
        let (tx, phase) = watch::channel(Phase::Queued);
        let future = lane.post(body.clone(), tx).boxed();
        self.requests.push(RequestState {
            body,
            probe,
            phase,
            future,
        });
    }

    // Drop the future to reset just this stream. Preserve normal long polls
    // unless the channel needs space for a fresh upload.
    fn release_slot(&mut self, now: Instant) {
        let candidate = self
            .requests
            .iter()
            .enumerate()
            .filter(|(_, r)| r.waiting(now, 3))
            .filter(|(_, r)| {
                r.probe
                    || self.history.iter().any(|s| {
                        s.body == r.body
                            && s.attempts < 3
                            && now.duration_since(s.created) <= COOLDOWN
                    })
            })
            .min_by_key(|(_, r)| !r.probe)
            .map(|(i, _)| i);
        if let Some(i) = candidate {
            let request = self.requests.remove(i);
            if !request.probe
                && let Some(s) = self.history.iter_mut().find(|s| s.body == request.body)
            {
                s.retired = true;
            }
        }
    }

    fn recover(&mut self, now: Instant) -> Option<Bytes> {
        self.history
            .retain(|s| now.duration_since(s.created) <= COOLDOWN);
        let mut probes = self.requests.iter().filter(|r| r.probe).count();
        for index in 0..self.history.len() {
            let s = &self.history[index];
            if s.attempts >= 3
                || s.last_probe
                    .is_some_and(|t| now.duration_since(t) < Duration::from_secs(2))
            {
                continue;
            }
            let mut overdue = s.retired;
            let mut blocked = false;
            for r in self.requests.iter().filter(|r| r.body == s.body) {
                overdue |= !r.probe && r.waiting(now, 3);
                blocked |= matches!(*r.phase.borrow(), Phase::Receiving)
                    || (r.probe && !r.waiting(now, 30));
            }
            if blocked {
                continue;
            }
            if !overdue
                && (index + 1 != self.history.len()
                    || !self.requests.is_empty()
                    || (s.last_probe.is_some()
                        && self
                            .progress
                            .is_some_and(|t| now.duration_since(t) < Duration::from_secs(1))))
            {
                continue;
            }
            if probes >= 2 || self.requests.iter().any(|r| r.probe && r.body == s.body) {
                let Some(i) = self
                    .requests
                    .iter()
                    .position(|r| r.probe && r.waiting(now, 30))
                else {
                    continue;
                };
                self.requests.remove(i);
                probes -= 1;
            }
            if self.room(s.body.len()) {
                let s = &mut self.history[index];
                s.attempts += 1;
                s.last_probe = Some(now);
                return Some(s.body.clone());
            }
        }
        None
    }

    fn queued(&self) -> bool {
        self.requests
            .iter()
            .any(|r| matches!(*r.phase.borrow(), Phase::Queued))
    }

    async fn receive(&mut self) -> Result<Option<Reply>> {
        // At most eight streams. Poll independently, so a long HTTP poll
        // never forces a completed reply to wait for an earlier request.
        let completed = poll_fn(|cx| {
            let queued = self.queued();
            for (i, r) in self.requests.iter_mut().enumerate() {
                if let Poll::Ready(reply) = r.future.as_mut().poll(cx) {
                    return Poll::Ready(Some((i, reply)));
                }
            }
            // Resume the packet reader as soon as the shared reservation
            // succeeds, without waiting for a long-poll response or timer.
            if queued && !self.queued() {
                Poll::Ready(None)
            } else {
                Poll::Pending
            }
        })
        .await;
        let Some((i, reply)) = completed else {
            return Ok(None);
        };
        let request = self.requests.remove(i);
        self.progress = Some(Instant::now());
        if let Ok(Reply::Data { body: data, .. }) = &reply
            && !data.is_empty()
            && let Some(s) = self.history.iter_mut().find(|s| s.body == request.body)
        {
            let id = &data[..data.len().min(24)];
            if s.reply_id.as_deref() != Some(id) {
                s.reply_id = Some(id.to_vec());
                s.attempts = 0;
            }
        }
        reply.map(Some)
    }
}

pub(super) struct Channel(Arc<Lane>);

impl Channel {
    pub(super) async fn bridge<S: AsyncRead + AsyncWrite + Unpin>(
        self,
        stream: S,
        tag: [u8; 4],
        decrypt: Cipher,
        mut encrypt: Cipher,
        stats: &super::Stats,
    ) -> Result<()> {
        let (reader, mut writer) = tokio::io::split(stream);
        // Keep the partially-read packet and cipher state across select!.
        let packets =
            stream::try_unfold((reader, decrypt), |(mut reader, mut cipher)| async move {
                match packet(&mut reader, &mut cipher, tag).await {
                    Ok(data) => Ok(Some((data, (reader, cipher)))),
                    Err(e)
                        if e.downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() == ErrorKind::UnexpectedEof) =>
                    {
                        Ok(None)
                    }
                    Err(e) => Err(e),
                }
            });
        tokio::pin!(packets);
        let mut queue = Queue::default();
        let mut pending: Option<Bytes> = None;
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            // Stop reading from this client while it waits on the shared
            // lane. Keep polling previous uploads, downloads and recovery.
            if let Some(next) = pending.take() {
                if queue.room(next.len()) {
                    queue.start(&self.0, next, false, stats);
                } else {
                    pending = Some(next);
                }
            } else if !queue.queued()
                && self.0.slots.available_permits() > 0
                && let Some(body) = queue.recover(Instant::now())
            {
                queue.start(&self.0, body, true, stats);
            }
            tokio::select! {
                input = packets.next(), if pending.is_none() && !queue.queued() => {
                    let Some(data) = input else { return Ok(()) };
                    pending = Some(data?);
                }
                result = queue.receive() => {
                    let Some(reply) = result? else { continue };
                    let error;
                    let data: &[u8] = match &reply {
                        Reply::Data { body, .. } => body,
                        Reply::Transport(code) => {
                            error = code.to_le_bytes();
                            &error
                        }
                    };
                    if data.is_empty() { continue; }
                    let mut frame = encode(data, tag)?;
                    encrypt.apply_keystream(&mut frame);
                    timeout(REQUEST_TIMEOUT, async {
                        writer.write_all(&frame).await?;
                        writer.flush().await
                    }).await??;
                    stats.down.fetch_add(data.len() as u64, Ordering::Relaxed);
                    if matches!(reply, Reply::Transport(_)) { return Ok(()); }
                }
                _ = tick.tick() => {
                    if pending.is_some() || self.0.waiting.load(Ordering::Relaxed) > 0 {
                        queue.release_slot(Instant::now());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ctr::cipher::KeyIvInit;
    use http::Response;
    use tokio::io::duplex;

    fn cipher() -> Cipher {
        Cipher::new(&[5; 32].into(), &[3; 16].into())
    }

    async fn decode(mut wire: Vec<u8>, tag: [u8; 4]) -> Result<Bytes> {
        cipher().apply_keystream(&mut wire);
        packet(&mut &wire[..], &mut cipher(), tag).await
    }

    #[tokio::test]
    async fn quick_ack_and_extended_lengths() {
        for tag in [ABRIDGED, [0xee; 4]] {
            for n in [24, 504, 508, 512] {
                let body = vec![42; n];
                let mut wire = encode(&body, tag).unwrap();
                wire[if tag == ABRIDGED { 0 } else { 3 }] |= 128;
                assert_eq!(decode(wire, tag).await.unwrap(), body);
            }
        }
        let oversized = (MAX_PACKET as u32 + 1).to_le_bytes();
        let err = decode(oversized.to_vec(), [0xee; 4]).await.unwrap_err();
        assert_eq!(err.to_string(), "invalid MTProto length");
    }

    #[tokio::test]
    async fn secure_mobile_padding_and_invalid_message_lengths() {
        for n in 0..=257 {
            let mut wire = (40 + n as u32).to_le_bytes().to_vec();
            wire.extend([0; 16]);
            wire.extend(20u32.to_le_bytes());
            wire.resize(44 + n, 9);
            let result = decode(wire.clone(), PADDED).await;
            if n == 257 {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap(), wire[4..44]);
            }
            wire[20..24].fill(0xff);
            assert!(decode(wire, PADDED).await.is_err());
        }
        for n in 0..=15 {
            let mut wire = (56 + n as u32).to_le_bytes().to_vec();
            wire.resize(60 + n, 1);
            assert_eq!(decode(wire, PADDED).await.unwrap().len(), 56);
        }
    }

    #[test]
    fn recovery_is_bounded_and_skips_handshakes_and_active_downloads() {
        let now = Instant::now();
        let mut queue = Queue::default();
        queue.remember(&Bytes::from(vec![0; 64]), now);
        assert!(queue.recover(now).is_none());
        let body = Bytes::from(vec![5; 48]);
        queue.remember(&body, now);
        let (phase, rx) = watch::channel(Phase::Upload);
        queue.requests.push(RequestState {
            body: body.clone(),
            phase: rx,
            probe: false,
            future: std::future::pending().boxed(),
        });
        let t = |n| now + Duration::from_secs(n);
        assert!(queue.recover(t(3)).is_none());
        phase.send_replace(Phase::Sent(t(4)));
        assert!(queue.recover(t(6)).is_none());
        assert_eq!(queue.recover(t(7)), Some(body.clone()));
        phase.send_replace(Phase::Receiving);
        assert!(queue.recover(t(10)).is_none());
        queue.requests.clear();
        assert_eq!(queue.recover(t(11)), Some(body.clone()));
        assert!(queue.recover(t(12)).is_none());
        assert_eq!(queue.recover(t(13)), Some(body));
        assert!(queue.recover(t(16)).is_none());
        assert!(queue.recover(t(31)).is_none());
        assert_eq!(queue.history.len(), 0);
    }

    // In-memory peer exercises real HTTP/2 framing, concurrent streams and
    // flow-control windows. No DNS lookup, socket or test authority needed.
    async fn peer(head_status: u16) -> Result<Arc<Lane>> {
        let (client, server) = duplex(8192);
        tokio::spawn(async move {
            let mut conn = h2::server::handshake(server).await.unwrap();
            let mut jobs = tokio::task::JoinSet::new();
            while let Some(Ok((request, mut send))) = conn.accept().await {
                assert_eq!(request.uri().path(), "/api");
                if request.method() == http::Method::HEAD {
                    send.send_response(
                        Response::builder().status(head_status).body(()).unwrap(),
                        true,
                    )
                    .unwrap();
                    continue;
                }
                assert_eq!(request.method(), http::Method::POST);
                assert_eq!(request.headers()[header::ACCEPT_ENCODING], "identity");
                jobs.spawn(async move {
                    let mut stream = request.into_body();
                    let mut body = Vec::new();
                    while let Some(Ok(part)) = stream.data().await {
                        body.extend_from_slice(&part);
                        stream.flow_control().release_capacity(part.len()).unwrap();
                    }
                    let mut builder = Response::builder();
                    match body[0] {
                        1 => std::future::pending::<()>().await,
                        2 => builder = builder.status(404),
                        3 => body = (-429i32).to_le_bytes().to_vec(),
                        4 => builder = builder.header(header::CONTENT_TYPE, "text/html"),
                        5 => body.push(0),
                        _ => {}
                    }
                    if let Ok(mut response) = send.send_response(builder.body(()).unwrap(), false) {
                        let _ = response.send_data(body.into(), true);
                    }
                });
            }
        });
        let lane = Lane::handshake(client, "https://kws1.example.test/api".parse()?).await?;
        Ok(Arc::new(lane))
    }

    async fn post(lane: &Lane, body: Vec<u8>) -> Result<Reply> {
        timeout(
            Duration::from_secs(3),
            lane.post(body.into(), watch::channel(Phase::Upload).0),
        )
        .await?
    }

    #[tokio::test]
    async fn preflight_errors_and_binary_errors_have_different_scopes() {
        assert!(peer(403).await.is_err());
        for status in [200, 405, 501] {
            let lane = peer(status).await.unwrap();
            assert!(matches!(
                post(&lane, vec![2; 40]).await,
                Ok(Reply::Transport(-404))
            ));
            assert!(matches!(
                post(&lane, vec![3; 40]).await,
                Ok(Reply::Transport(-429))
            ));
            assert!(lane.failed.borrow().is_none());
            assert!(post(&lane, vec![4; 40]).await.is_err());
            assert!(lane.failed.borrow().is_some());
            assert!(post(&lane, vec![5; 40]).await.is_err());
        }
    }

    #[tokio::test]
    async fn independent_streams_and_window_credit() {
        let lane = peer(200).await.unwrap();
        let slow = post(&lane, vec![1; 24]);
        tokio::pin!(slow);
        let data = vec![9; 512 * 1024];
        let fast = post(&lane, data.clone());
        let reply = tokio::select! {
            biased;
            _=&mut slow=>panic!("long poll blocked an unrelated stream"),
            r=fast=>r.unwrap(),
        };
        let Reply::Data { body, .. } = &reply else {
            panic!()
        };
        assert_eq!(*body, data);
        assert_eq!(lane.downloads.available_permits(), LANE_BYTES - data.len());
        drop(reply);
        assert_eq!(lane.downloads.available_permits(), LANE_BYTES);
    }

    #[tokio::test]
    async fn transport_error_delivered_before_close_on_native_stream() {
        let lane = peer(200).await.unwrap();
        let stats = super::super::Stats::default();
        let (mut client, server) = duplex(64);
        let bridge = Channel(lane).bridge(server, ABRIDGED, cipher(), cipher(), &stats);
        let send = async {
            let mut wire = encode(&[2; 24], ABRIDGED).unwrap();
            cipher().apply_keystream(&mut wire);
            client.write_all(&wire).await.unwrap();
            let mut reply = Vec::new();
            client.read_to_end(&mut reply).await.unwrap();
            cipher().apply_keystream(&mut reply);
            assert_eq!(reply, encode(&(-404i32).to_le_bytes(), ABRIDGED).unwrap());
        };
        timeout(Duration::from_secs(2), async {
            tokio::join!(send, bridge).1
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(stats.up.load(Ordering::Relaxed), 24);
        assert_eq!(stats.down.load(Ordering::Relaxed), 4);
    }

    #[tokio::test]
    async fn native_stream_flushes_a_ready_reply_before_an_older_poll() {
        let lane = peer(200).await.unwrap();
        let stats = super::super::Stats::default();
        let (mut client, server) = duplex(8);
        let buffered = tokio::io::BufStream::new(server);
        let bridge = Channel(lane.clone()).bridge(buffered, ABRIDGED, cipher(), cipher(), &stats);
        let send = async move {
            let mut wire = encode(&[1; 24], ABRIDGED).unwrap();
            let expected = encode(&[8; 24], ABRIDGED).unwrap();
            wire.extend_from_slice(&expected);
            cipher().apply_keystream(&mut wire);
            client.write_all(&wire).await.unwrap();
            let mut reply = [0; 25];
            client.read_exact(&mut reply).await.unwrap();
            cipher().apply_keystream(&mut reply);
            assert_eq!(reply.as_slice(), expected.as_slice());
        };
        timeout(Duration::from_secs(2), async {
            tokio::join!(send, bridge).1
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(stats.up.load(Ordering::Relaxed), 48);
        assert_eq!(stats.down.load(Ordering::Relaxed), 24);
        assert_eq!(lane.slots.available_permits(), 64);
        assert_eq!(lane.uploads.available_permits(), LANE_BYTES);
    }

    #[tokio::test]
    async fn cancellation_releases_a_partial_upload_reservation() {
        let lane = peer(200).await.unwrap();
        let _bytes = lane.uploads.acquire_many(LANE_BYTES as u32).await.unwrap();
        let mut queue = Queue::default();
        queue.start(
            &lane,
            Bytes::from(vec![9; 24]),
            false,
            &super::super::Stats::default(),
        );
        assert!(queue.receive().now_or_never().is_none());
        assert!(queue.queued());
        assert_eq!(lane.waiting.load(Ordering::Relaxed), 1);
        assert_eq!(lane.slots.available_permits(), 63);
        drop(queue);
        assert_eq!(lane.waiting.load(Ordering::Relaxed), 0);
        assert_eq!(lane.slots.available_permits(), 64);
        assert!(lane.failed.borrow().is_none());
    }

    #[tokio::test]
    async fn pool_respects_cooldown_and_dc_allowlist() {
        let pool = Pool::default();
        let lane = peer(200).await.unwrap();
        let domains = ["example.test".to_owned()];
        pool.0[0].lock().await.active = Some((domains[0].clone(), lane.clone()));
        assert!(pool.open(0, &domains).await.is_none());
        assert!(Arc::ptr_eq(&pool.open(1, &domains).await.unwrap().0, &lane));
        lane.failed.send_replace(Some(Instant::now()));
        assert!(pool.open(1, &domains).await.is_none());
    }
}
