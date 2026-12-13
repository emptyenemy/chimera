//! DNS A queries shared by Hosts and the DNS provider diagnostics.
use anyhow::{Context as _, Result, ensure};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

fn question(domain: &str) -> Result<Vec<u8>> {
    let name = idna::domain_to_ascii(domain.trim_end_matches('.'))
        .map_err(|_| anyhow::anyhow!("Invalid DNS name"))?;
    ensure!(super::valid_host(&name), "Invalid DNS name");
    let mut out = rand::random::<u16>().to_be_bytes().to_vec();
    out.extend([1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        ensure!(!label.is_empty() && label.len() <= 63, "Invalid DNS label");
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.extend([0, 0, 1, 0, 1]);
    Ok(out)
}

fn take<'a>(buf: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    buf.split_off(..n).context("Short DNS response")
}

fn response(mut data: &[u8], request: &[u8]) -> Result<(u8, Vec<Ipv4Addr>)> {
    let header = take(&mut data, 12)?;
    ensure!(
        header[..2] == request[..2] && header[2] & 0xfa == 0x80 && header[4..6] == [0, 1],
        "Invalid DNS response header"
    );
    ensure!(
        take(&mut data, request.len() - 12)?.eq_ignore_ascii_case(&request[12..]),
        "Unrelated DNS response"
    );
    let code = header[3] & 0xf;
    let mut ips = Vec::new();
    for _ in 0..u16::from_be_bytes([header[6], header[7]]) {
        // Skip the owner name without dereferencing potentially cyclic compression pointers.
        loop {
            let n = take(&mut data, 1)?[0];
            match n {
                0 => break,
                1..=63 => {
                    take(&mut data, n as usize)?;
                }
                192..=255 => {
                    take(&mut data, 1)?;
                    break;
                }
                _ => anyhow::bail!("Invalid DNS compression"),
            }
        }
        let rr = take(&mut data, 10)?;
        let value = take(&mut data, u16::from_be_bytes([rr[8], rr[9]]) as usize)?;
        if code == 0 && rr[..4] == [0, 1, 0, 1] && value.len() == 4 {
            ips.push(Ipv4Addr::new(value[0], value[1], value[2], value[3]));
        }
    }
    Ok((code, ips))
}

pub fn query(
    domain: &str,
    server: &str,
    tcp: bool,
    timeout: Duration,
) -> Result<(u8, Vec<Ipv4Addr>)> {
    let addr = server
        .parse::<IpAddr>()
        .map(|ip| SocketAddr::new(ip, 53))
        .or_else(|_| server.parse::<SocketAddr>())?;
    let request = question(domain)?;
    if tcp {
        let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        stream.write_all(&(request.len() as u16).to_be_bytes())?;
        stream.write_all(&request)?;
        let mut size = [0; 2];
        stream.read_exact(&mut size)?;
        let mut packet = vec![0; u16::from_be_bytes(size) as usize];
        stream.read_exact(&mut packet)?;
        response(&packet, &request)
    } else {
        let socket = UdpSocket::bind(if addr.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        })?;
        socket.connect(addr)?;
        socket.set_read_timeout(Some(timeout))?;
        socket.set_write_timeout(Some(timeout))?;
        socket.send(&request)?;
        let mut packet = [0; 4096];
        let n = socket.recv(&mut packet)?;
        response(&packet[..n], &request)
    }
}

fn doh_query(domain: &str, url: &str, timeout: Duration) -> Result<Vec<Ipv4Addr>> {
    let request = question(domain)?;
    // Resolve a whole list using one connection pool, rather than a new TLS
    // handshake and a new runtime per name.
    static HTTP: std::sync::LazyLock<reqwest::Result<reqwest::blocking::Client>> =
        std::sync::LazyLock::new(|| {
            reqwest::blocking::Client::builder()
                .https_only(true)
                .pool_idle_timeout(Duration::from_secs(10))
                .user_agent("chimera")
                .build()
        });
    let http = HTTP
        .as_ref()
        .map_err(|_| anyhow::anyhow!("DoH client unavailable"))?;
    let reply = http
        .post(url)
        .timeout(timeout)
        .header("Content-Type", "application/dns-message")
        .header("Accept", "application/dns-message")
        .body(request.clone())
        .send()?
        .error_for_status()?;
    let mut packet = Vec::new();
    reply.take(65536).read_to_end(&mut packet)?;
    ensure!(packet.len() < 65536, "DNS response too large");
    Ok(response(&packet, &request)?.1)
}

pub fn resolve(
    domain: &str,
    doh: Option<&str>,
    servers: &[String],
    timeout: Duration,
) -> Vec<String> {
    let preferred = doh
        .filter(|url| !url.is_empty())
        .and_then(|url| doh_query(domain, url, timeout).ok());
    preferred
        .into_iter()
        .chain(
            servers
                .iter()
                .take_while(|_| !crate::host::closing())
                .filter_map(|s| query(domain, s, false, timeout).ok().map(|(_, ips)| ips)),
        )
        .find(|ips| !ips.is_empty())
        .unwrap_or_default()
        .into_iter()
        .map(|ip| ip.to_string())
        .collect()
}

// The first valid result wins; lagging transports finish within their own timeout.
fn race(domain: &str, servers: &[String], tcp_too: bool, timeout: Duration) -> Vec<String> {
    let (tx, rx) = mpsc::channel();
    for server in servers.iter().take(16) {
        for tcp in [false, true].into_iter().take(if tcp_too { 2 } else { 1 }) {
            let (tx, server, domain) = (tx.clone(), server.clone(), domain.to_owned());
            thread::spawn(move || {
                if let Ok((0, ips)) = query(&domain, &server, tcp, timeout)
                    && !ips.is_empty()
                {
                    let _ = tx.send(ips);
                }
            });
        }
    }
    drop(tx);
    rx.recv_timeout(timeout)
        .unwrap_or_default()
        .iter()
        .map(ToString::to_string)
        .collect()
}

pub fn timed_resolve(
    domain: &str,
    doh: Option<&str>,
    servers: &[String],
    timeout: Duration,
) -> (Vec<String>, u64) {
    let started = Instant::now();
    let ips = if servers.is_empty() {
        resolve(domain, doh, servers, timeout)
    } else {
        race(domain, servers, false, timeout)
    };
    (ips, started.elapsed().as_millis() as u64)
}

pub fn ping_dns(server: &str, domain: &str, timeout: Duration) -> Value {
    let started = Instant::now();
    let ok = !race(domain, &[server.to_owned()], true, timeout).is_empty();
    json!({"server":server,"ok":ok,"ms":ok.then(||started.elapsed().as_millis() as u64)})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wire_parser_rejects_truncation_and_wrong_request() {
        let q = question("Example.org").unwrap();
        let mut data = q.clone();
        data[2] = 0x81;
        data[7] = 1;
        data.extend([192, 12, 0, 1, 0, 1, 0, 0, 0, 30, 0, 4, 10, 0, 0, 1]);
        assert_eq!(
            response(&data, &q).unwrap(),
            (0, vec![Ipv4Addr::new(10, 0, 0, 1)])
        );
        for n in 0..data.len() {
            assert!(response(&data[..n], &q).is_err());
        }
        data[0] ^= 1;
        assert!(response(&data, &q).is_err());
    }
    #[test]
    fn idn_lengths_and_rcode() {
        let mut q = question("пример.рф.").unwrap();
        assert_eq!(q[12] as usize, "xn--e1afmkfd".len());
        let request = q.clone();
        q[2] = 0x81;
        q[3] = 0x83;
        assert_eq!(response(&q, &request).unwrap(), (3, vec![]));
        assert!(question("a..example").is_err());
        assert!(question("bad\nname").is_err());
    }
}
