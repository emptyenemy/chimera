//! Local Telegram MTProxy transport for the "ee" secret format.
//!
//! This layer frames MTProto messages. The client authenticates
//! the transcript using the configured shared secret. Payload encryption stays
//! in the MTProto layer. See also Flowseal's tg-ws-proxy (LICENSE in this folder).

use std::io::{self, ErrorKind};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use bytes::{Buf, BufMut, Bytes, BytesMut};
use hmac::{Hmac, KeyInit, Mac};
use rand::RngExt;
use sha2::Sha256;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_util::codec::{Decoder, Encoder, Framed};
use tokio_util::io::{SinkWriter, StreamReader};

const HANDSHAKE: u8 = 0x16;
const APP_DATA: u8 = 0x17;
const CCS: &[u8] = &[0x14, 3, 3, 0, 1, 1];
const MAX_RECORD: usize = 16_384;
const RANDOM: std::ops::Range<usize> = 11..43;
const X25519: u16 = 0x001d;
const HYBRID: u16 = 0x11ec;
const KEY_SHARE: u16 = 0x0033;
const CIPHERS: [u16; 3] = [0x1301, 0x1303, 0x1302];

/// Keep validated randoms across listener restarts. A timestamp can be
/// accepted 120 seconds on either side of the current time.
#[derive(Default)]
struct ReplayWindow {
    entries: std::collections::HashSet<[u8; 32]>,
    queue: std::collections::VecDeque<(std::time::Instant, [u8; 32])>,
}
impl ReplayWindow {
    fn insert(&mut self, random: [u8; 32], now: std::time::Instant) -> bool {
        while self.queue.front().is_some_and(|(expiry, _)| *expiry <= now) {
            if let Some((_, key)) = self.queue.pop_front() {
                self.entries.remove(&key);
            }
        }
        if self.entries.contains(&random) {
            return false;
        }
        if self.queue.len() >= 65536
            && let Some((_, key)) = self.queue.pop_front()
        {
            self.entries.remove(&key);
        }
        self.entries.insert(random);
        self.queue
            .push_back((now + std::time::Duration::from_secs(241), random));
        true
    }
}
static RECENT: std::sync::LazyLock<parking_lot::Mutex<ReplayWindow>> =
    std::sync::LazyLock::new(Default::default);

pub(super) type Stream<S> = SinkWriter<StreamReader<Framed<S, Records>, Bytes>>;

/// The caller owns the handshake timeout. Reject unauthenticated clients
/// locally. Never forward their bytes, and never fall back to plaintext.
pub(super) async fn accept<S: AsyncRead + AsyncWrite + Unpin>(
    mut client: S,
    secret: &[u8],
    domain: &str,
) -> Result<Option<Stream<S>>> {
    let framed = !domain.is_empty();
    if framed {
        let mut header = [0; 5];
        client.read_exact(&mut header[..1]).await?;
        if header[0] != HANDSHAKE {
            return Ok(None);
        }
        client.read_exact(&mut header[1..]).await?;
        let size = u16::from_be_bytes([header[3], header[4]]) as usize;
        if !(38..=MAX_RECORD).contains(&size) {
            return Ok(None);
        }
        let mut hello = header.to_vec();
        hello.resize(5 + size, 0);
        client.read_exact(&mut hello[5..]).await?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        if !authenticated(&hello, secret, now) {
            return Ok(None);
        }
        let random = hello[RANDOM]
            .try_into()
            .expect("authenticated 32-byte random");
        if !RECENT.lock().insert(random, std::time::Instant::now()) {
            return Ok(None);
        }
        client.write_all(&reply(&hello, secret)).await?;
        client.flush().await?;
    }
    let codec = Records { framed, left: 0 };
    Ok(Some(SinkWriter::new(StreamReader::new(Framed::new(
        client, codec,
    )))))
}

fn mac(secret: &[u8]) -> Hmac<Sha256> {
    Hmac::new_from_slice(secret).expect("HMAC accepts keys of any length")
}

fn authenticated(hello: &[u8], secret: &[u8], now: u64) -> bool {
    if hello.len() < RANDOM.end || hello[0] != HANDSHAKE || hello[5] != 1 {
        return false;
    }
    let random = &hello[RANDOM];
    let mut tag = mac(secret);
    tag.update(&hello[..RANDOM.start]);
    tag.update(&[0; 32]);
    tag.update(&hello[RANDOM.end..]);
    // The first 28 bytes are the authenticator, the final 4 carry the time.
    if tag.clone().verify_truncated_left(&random[..28]).is_err() {
        return false;
    }
    let expected = tag.finalize().into_bytes();
    let time = u32::from_le_bytes(std::array::from_fn(|i| expected[28 + i] ^ random[28 + i]));
    now.abs_diff(u64::from(time)) <= 120
}

fn vector<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
    let length = data.try_get_u16().ok()? as usize;
    data.split_off(..length)
}

fn short_vector<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
    let length = *data.split_off_first()? as usize;
    data.split_off(..length)
}

/// Parse length-prefixed fields *within* their enclosing vector. Legacy
/// clients with no usable extension list get the original X25519 response.
fn negotiate(hello: &[u8]) -> Option<(u16, u16)> {
    let mut input = hello.get(RANDOM.end..)?;
    short_vector(&mut input)?; // session ID
    let suites = vector(&mut input)?;
    let cipher = CIPHERS
        .into_iter()
        .find(|suite| suites.as_chunks::<2>().0.contains(&suite.to_be_bytes()))
        .unwrap_or(CIPHERS[0]);
    short_vector(&mut input)?; // compression methods
    let mut extensions = vector(&mut input)?;
    while !extensions.is_empty() {
        let kind = extensions.try_get_u16().ok()?;
        let mut value = vector(&mut extensions)?;
        if kind == KEY_SHARE {
            let mut keys = vector(&mut value)?;
            while !keys.is_empty() {
                let group = keys.try_get_u16().ok()?;
                let key = vector(&mut keys)?;
                if group == HYBRID && key.len() == 1216 {
                    return Some((cipher, HYBRID));
                }
            }
        }
    }
    Some((cipher, X25519))
}

/// Telegram authenticates exactly three records, with the server random
/// field zeroed while computing the tag over the entire response.
fn reply(hello: &[u8], secret: &[u8]) -> Vec<u8> {
    let (cipher, group) = negotiate(hello).unwrap_or((CIPHERS[0], X25519));
    let key_len = if group == HYBRID { 1088 + 32 } else { 32 };
    let extensions_len = 6 + 8 + key_len;
    let body_len = 2 + 32 + 33 + 3 + 2 + extensions_len;
    let mut rng = rand::rng();
    let payload_len: u16 = rng.random_range(64..=160);
    let mut out = Vec::with_capacity((body_len + payload_len + 20) as usize);

    out.extend_from_slice(&[HANDSHAKE, 3, 3]);
    out.put_u16(body_len + 4);
    out.extend_from_slice(&[2, 0]);
    out.put_u16(body_len);
    out.extend_from_slice(&[3, 3]);
    out.extend_from_slice(&[0; 32]);
    out.push(32);
    let session = hello
        .get(44..76)
        .filter(|_| hello[43] == 32)
        .unwrap_or(&[0; 32]);
    out.extend_from_slice(session);
    out.put_u16(cipher);
    out.push(0);
    out.put_u16(extensions_len);
    out.extend_from_slice(&[0, 0x2b, 0, 2, 3, 4]);
    out.put_u16(KEY_SHARE);
    out.put_u16(4 + key_len);
    out.put_u16(group);
    out.put_u16(key_len);
    // MTProto does not derive stream keys from this field.
    let key_start = out.len();
    out.resize(key_start + key_len as usize, 0);
    rng.fill(&mut out[key_start..]);
    *out.last_mut().unwrap() &= 0x7f;
    out.extend_from_slice(CCS);
    out.extend_from_slice(&[APP_DATA, 3, 3]);
    out.put_u16(payload_len);
    let start = out.len();
    out.resize(start + payload_len as usize, 0);
    rng.fill(&mut out[start..]);

    let mut tag = mac(secret);
    tag.update(&hello[RANDOM]);
    tag.update(&out);
    out[RANDOM].copy_from_slice(&tag.finalize().into_bytes());
    out
}

pub(super) struct Records {
    framed: bool,
    left: usize,
}

impl Decoder for Records {
    type Item = Bytes;
    type Error = io::Error;

    fn decode(&mut self, data: &mut BytesMut) -> io::Result<Option<Bytes>> {
        if !self.framed {
            return Ok((!data.is_empty()).then(|| data.split().freeze()));
        }
        while self.left == 0 {
            if data.len() < 5 {
                return Ok(None);
            }
            if data[..5] == CCS[..5] {
                if data.len() < CCS.len() {
                    return Ok(None);
                }
                if !data.starts_with(CCS) {
                    return Err(ErrorKind::InvalidData.into());
                }
                data.advance(CCS.len());
                continue;
            }
            let size = u16::from_be_bytes([data[3], data[4]]) as usize;
            if data[..3] != [APP_DATA, 3, 3] || size > MAX_RECORD {
                return Err(ErrorKind::InvalidData.into());
            }
            data.advance(5);
            self.left = size;
        }
        // Do not wait for a whole record when the caller only needs a prefix.
        let take = self.left.min(data.len());
        self.left -= take;
        Ok((take != 0).then(|| data.split_to(take).freeze()))
    }

    fn decode_eof(&mut self, data: &mut BytesMut) -> io::Result<Option<Bytes>> {
        let next = self.decode(data)?;
        if next.is_none() && (self.left != 0 || !data.is_empty()) {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        Ok(next)
    }
}

impl Encoder<&[u8]> for Records {
    type Error = io::Error;

    fn encode(&mut self, data: &[u8], out: &mut BytesMut) -> io::Result<()> {
        if !self.framed {
            out.extend_from_slice(data);
        } else {
            for part in data.chunks(MAX_RECORD) {
                out.extend_from_slice(&[APP_DATA, 3, 3]);
                out.put_u16(part.len() as u16);
                out.extend_from_slice(part);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    const KEY: &[u8] = &[0x35; 16];

    fn client_hello(timestamp: u32, share: u16) -> Vec<u8> {
        let mut data = vec![0x16, 3, 1, 0, 0, 1, 0, 0, 0, 3, 3];
        data.extend_from_slice(&[0; 32]);
        data.push(32);
        data.extend_from_slice(&[0xa5; 32]);
        data.extend_from_slice(&[0, 4, 0x13, 2, 0x13, 3, 1, 0]);
        data.put_u16(share + 10);
        data.put_u16(0x0033);
        data.put_u16(share + 6);
        data.put_u16(share + 4);
        data.put_u16(0x11ec);
        data.put_u16(share);
        data.resize(data.len() + share as usize, 0);
        let len = data.len() as u16;
        data[3..5].copy_from_slice(&(len - 5).to_be_bytes());
        data[7..9].copy_from_slice(&(len - 9).to_be_bytes());

        let mut tag = mac(KEY).chain_update(&data).finalize().into_bytes();
        for (byte, t) in tag[28..].iter_mut().zip(timestamp.to_le_bytes()) {
            *byte ^= t;
        }
        data[11..43].copy_from_slice(&tag);
        data
    }

    #[test]
    fn replay_expires_only_after_the_entire_timestamp_window() {
        let mut cache = ReplayWindow::default();
        let now = std::time::Instant::now();
        assert!(cache.insert([7; 32], now));
        assert!(!cache.insert([7; 32], now + std::time::Duration::from_secs(240)));
        assert!(cache.insert([7; 32], now + std::time::Duration::from_secs(241)));
        assert_eq!(cache.entries.len(), 1);
    }
    #[test]
    fn mac_and_time_window() {
        let mut hello = client_hello(1_900_000_000, 1216);
        assert!(authenticated(&hello, KEY, 1_899_999_880));
        assert!(authenticated(&hello, KEY, 1_900_000_120));
        assert!(!authenticated(&hello, KEY, 1_900_000_121));
        assert!(!authenticated(&hello, b"wrong", 1_900_000_000));
        hello[60] ^= 1;
        assert!(!authenticated(&hello, KEY, 1_900_000_000));
        assert!(!authenticated(&hello[..42], KEY, 1_900_000_000));
    }

    #[test]
    fn negotiated_response_and_transcript_authentication() {
        for (size, group, key_len) in [(1216, HYBRID, 1120u16), (100, X25519, 32)] {
            let hello = client_hello(0, size);
            let mut answer = reply(&hello, KEY);
            assert_eq!(&answer[44..76], &[0xa5; 32]);
            assert_eq!(&answer[76..78], &[0x13, 3]);
            assert_eq!(&answer[91..93], &group.to_be_bytes());
            assert_eq!(&answer[93..95], &key_len.to_be_bytes());
            let end = 5 + u16::from_be_bytes([answer[3], answer[4]]) as usize;
            assert_eq!(end, 95 + key_len as usize);
            assert_eq!(&answer[end..end + 6], CCS);
            assert_eq!(&answer[end + 6..end + 9], &[0x17, 3, 3]);
            let length = u16::from_be_bytes([answer[end + 9], answer[end + 10]]) as usize;
            assert!((64..=160).contains(&length));
            assert_eq!(answer.len(), end + 11 + length);
            let tag = answer[11..43].to_vec();
            answer[11..43].fill(0);
            mac(KEY)
                .chain_update(&hello[11..43])
                .chain_update(&answer)
                .verify_slice(&tag)
                .unwrap();
        }
    }

    #[test]
    fn malformed_extensions_and_truncated_streams() {
        let hello = client_hello(0, 1216);
        for n in 0..hello.len() {
            assert!(negotiate(&hello[..n]).is_none());
        }
        let mut codec = Records {
            framed: true,
            left: 0,
        };
        let mut data = BytesMut::from(&[0x17, 3, 3, 0, 2, 4][..]);
        assert_eq!(codec.decode(&mut data).unwrap().unwrap().as_ref(), &[4]);
        assert_eq!(
            codec.decode_eof(&mut data).unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        );
        for invalid in [[0x17, 3, 3, 0x40, 1], [0x16, 3, 3, 0, 1]] {
            let mut codec = Records {
                framed: true,
                left: 0,
            };
            assert_eq!(
                codec
                    .decode(&mut BytesMut::from(&invalid[..]))
                    .unwrap_err()
                    .kind(),
                ErrorKind::InvalidData
            );
        }
    }

    #[tokio::test]
    async fn anonymous_client_gets_no_response() {
        let (mut client, server) = duplex(1024);
        client.write_all(&client_hello(0, 0)).await.unwrap();
        assert!(accept(server, KEY, "example.org").await.unwrap().is_none());
        assert_eq!(client.read(&mut [0]).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn unframed_transport_preserves_all_bytes() {
        let (mut client, server) = duplex(128);
        let mut stream = accept(server, KEY, "").await.unwrap().unwrap();
        let data = [0x16; 64];
        client.write_all(&data).await.unwrap();
        let mut buf = [0; 64];
        stream.read_exact(&mut buf).await.unwrap();
        assert_eq!(buf, data);
        stream.write_all(&buf).await.unwrap();
        stream.flush().await.unwrap();
        client.read_exact(&mut buf).await.unwrap();
        assert_eq!(buf, data);
    }

    #[tokio::test]
    async fn fragmented_handshake_then_bidirectional_frames() {
        let (mut client, server) = duplex(11);
        let task = tokio::spawn(async move {
            let mut stream = accept(server, KEY, "example.org").await.unwrap().unwrap();
            let mut buf = [0; 4];
            stream.read_exact(&mut buf).await.unwrap();
            assert_eq!(buf, [1, 2, 3, 4]);
            stream.write_all(&vec![7; MAX_RECORD + 3]).await.unwrap();
            stream.shutdown().await.unwrap();
        });
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        client
            .write_all(&client_hello(now as u32, 1216))
            .await
            .unwrap();
        for kind in [0x16, 0x14, 0x17] {
            assert_eq!(client.read_u8().await.unwrap(), kind);
            assert_eq!(client.read_u16().await.unwrap(), 0x0303);
            let len = client.read_u16().await.unwrap();
            client.read_exact(&mut vec![0; len as usize]).await.unwrap();
        }
        client.write_all(CCS).await.unwrap();
        client
            .write_all(&[0x17, 3, 3, 0, 1, 1, 0x17, 3, 3, 0, 3, 2, 3, 4])
            .await
            .unwrap();
        for size in [MAX_RECORD, 3] {
            assert_eq!(client.read_u8().await.unwrap(), 0x17);
            assert_eq!(client.read_u16().await.unwrap(), 0x0303);
            assert_eq!(client.read_u16().await.unwrap() as usize, size);
            let mut buf = vec![0; size];
            client.read_exact(&mut buf).await.unwrap();
            assert!(buf.iter().all(|&x| x == 7));
        }
        task.await.unwrap();
    }
}
