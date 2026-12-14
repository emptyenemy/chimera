//! HTTP/1.1 framing on one loopback socket. No redirects, proxies, chunked
//! bodies, pipelining, or automatic retries (commands may be destructive).
use super::*;
use hmac::{Hmac, KeyInit, Mac};
use httparse::{EMPTY_HEADER, Header};
use serde_json::json;
use sha2::Sha256;
use std::io::{BufRead, BufReader};
use std::time::Instant;
use subtle::ConstantTimeEq;

const HEAD_LIMIT: usize = 8192;
const TIMEOUT: Duration = Duration::from_secs(8);
type Socket = BufReader<TcpStream>;

fn setup(stream: TcpStream) -> io::Result<Socket> {
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    Ok(BufReader::new(stream))
}

fn read_head(socket: &mut Socket, timeout: Duration) -> Result<Vec<u8>> {
    let mut buffer = vec![];
    let deadline = Instant::now() + timeout;
    while !buffer.ends_with(b"\r\n\r\n") {
        ensure!(
            Instant::now() < deadline && buffer.len() < HEAD_LIMIT,
            "Invalid HTTP headers"
        );
        let remain = HEAD_LIMIT - buffer.len();
        let size = (&mut *socket)
            .take(remain as u64)
            .read_until(b'\n', &mut buffer)?;
        ensure!(size > 0, "Control socket closed");
    }
    Ok(buffer)
}

fn header<'a>(headers: &[Header<'a>], name: &str) -> Result<Option<&'a str>> {
    let mut entries = headers.iter().filter(|h| h.name.eq_ignore_ascii_case(name));
    let value = entries
        .next()
        .map(|h| std::str::from_utf8(h.value))
        .transpose()?;
    ensure!(entries.next().is_none(), "Repeated HTTP header");
    Ok(value)
}

fn length(headers: &[Header], max: usize) -> Result<usize> {
    ensure!(
        header(headers, "Transfer-Encoding")?.is_none(),
        "Unexpected transfer encoding"
    );
    let len = header(headers, "Content-Length")?.unwrap_or("0").parse()?;
    ensure!(len <= max, "Control message too large");
    Ok(len)
}

fn body(socket: &mut Socket, size: usize) -> Result<Value> {
    let mut bytes = vec![0; size];
    let deadline = Instant::now() + TIMEOUT;
    let mut n = 0;
    while n < size {
        ensure!(Instant::now() < deadline, "Control message timed out");
        let read = socket.read(&mut bytes[n..])?;
        ensure!(read > 0, "Incomplete control message");
        n += read;
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn send(socket: &mut Socket, status: &str, data: Value, keep: bool) -> Result<()> {
    let bytes = serde_json::to_vec(&data)?;
    ensure!(bytes.len() <= MAX_RESPONSE, "Control response too large");
    let connection = if keep { "keep-alive" } else { "close" };
    let stream = socket.get_mut();
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: {connection}\r\n\r\n",
        bytes.len()
    )?;
    stream.write_all(&bytes)?;
    Ok(())
}

fn proof(info: &Discovery, nonce: &str) -> Result<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(info.token.as_bytes())?;
    mac.update(b"chimera control server v1/");
    mac.update(nonce.as_bytes());
    Ok(URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()))
}

fn check_origin(headers: &[Header], port: u16) -> Result<bool> {
    let host = header(headers, "Host")?.unwrap_or_default();
    let origin = header(headers, "Origin")?;
    let allowed = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    Ok(allowed.iter().any(|name| name.eq_ignore_ascii_case(host))
        && origin.is_none_or(|value| {
            allowed
                .iter()
                .any(|name| value.eq_ignore_ascii_case(&format!("http://{name}")))
        }))
}

pub(super) fn serve(stream: TcpStream, ctx: &Context, info: &Discovery) -> Result<()> {
    let mut socket = setup(stream)?;
    let bad = || json!({"ok":false,"code":"bad_request","error":ctx.tr("msg.modules.control.malformed_request")});
    let forbidden = || json!({"ok":false,"code":"forbidden","error":ctx.tr("msg.modules.control.access_denied")});
    for first in [true, false] {
        let bytes = read_head(&mut socket, TIMEOUT)?;
        let mut storage = [EMPTY_HEADER; 32];
        let mut req = httparse::Request::new(&mut storage);
        if !req.parse(&bytes)?.is_complete() {
            return send(&mut socket, "400 Bad Request", bad(), false);
        }
        let path = req
            .path
            .unwrap_or_default()
            .split('?')
            .next()
            .unwrap_or_default();
        let method = req.method.unwrap_or_default();
        let headers = req.headers;
        if !check_origin(headers, info.port).unwrap_or(false) {
            return send(&mut socket, "403 Forbidden", forbidden(), false);
        }
        if first && method == "GET" && path == "/proof" {
            let nonce = header(headers, "X-Chimera-Challenge")?.unwrap_or_default();
            if nonce.len() != 43 || length(headers, 0).is_err() {
                return send(&mut socket, "400 Bad Request", bad(), false);
            }
            send(
                &mut socket,
                "200 OK",
                json!({"proof":proof(info, nonce)?}),
                true,
            )?;
            continue;
        }
        let given = header(headers, "X-Chimera-Token")
            .ok()
            .flatten()
            .unwrap_or_default();
        if !bool::from(info.token.as_bytes().ct_eq(given.as_bytes())) {
            return send(&mut socket, "403 Forbidden", forbidden(), false);
        }
        if method == "GET" && path == "/hello" {
            return send(
                &mut socket,
                "200 OK",
                json!({"protocol":info.protocol, "version":info.version, "pid":info.pid}),
                false,
            );
        }
        if method != "POST" || !matches!(path, "/api" | "/control" | "/command") {
            return send(
                &mut socket,
                "404 Not Found",
                json!({"ok":false,"code":"not_found"}),
                false,
            );
        }
        let Ok(len) = length(headers, MAX_REQUEST) else {
            return send(&mut socket, "400 Bad Request", bad(), false);
        };
        let Ok(data @ Value::Object(_)) = body(&mut socket, len) else {
            return send(&mut socket, "400 Bad Request", bad(), false);
        };
        if path == "/control" && !matches!(data["action"].as_str(), Some("quit" | "restart")) {
            return send(&mut socket, "400 Bad Request", bad(), false);
        }
        if crate::host::starting()
            && !(path == "/command"
                && (data["args"] == json!(["@hello"]) || data["args"] == json!(["@stop"])))
        {
            return send(
                &mut socket,
                "200 OK",
                json!({"ok":false,"code":"starting","error":"Chimera is starting"}),
                false,
            );
        }
        if crate::host::closing() && !(path == "/command" && data["args"] == json!(["@hello"])) {
            return send(
                &mut socket,
                "200 OK",
                json!({"ok":false,"code":"closing","error":"Chimera is shutting down"}),
                false,
            );
        }
        let response = match commands::dispatch(ctx, path, data) {
            Ok(data) => json!({"ok":true,"data":data}),
            Err(error) if error.is::<commands::Forbidden>() => forbidden(),
            Err(error) => {
                json!({"ok":false,"code":"error","error":crate::diagnostics::mask(&error.to_string())})
            }
        };
        return send(&mut socket, "200 OK", response, false);
    }
    Ok(())
}

fn response(socket: &mut Socket, wait: Duration) -> Result<Value> {
    socket.get_ref().set_read_timeout(Some(wait))?;
    let bytes = read_head(socket, wait)?;
    let mut headers = [EMPTY_HEADER; 32];
    let mut reply = httparse::Response::new(&mut headers);
    ensure!(
        reply.parse(&bytes)?.is_complete() && reply.code == Some(200),
        "Invalid control response"
    );
    body(socket, length(reply.headers, MAX_RESPONSE)?)
}

pub(super) fn call(stream: TcpStream, info: &Discovery, payload: &Value) -> Result<Value> {
    let mut socket = setup(stream)?;
    let host = format!("127.0.0.1:{}", info.port);
    let nonce = random_key()?;
    write!(
        socket.get_mut(),
        "GET /proof HTTP/1.1\r\nHost: {host}\r\nX-Chimera-Challenge: {nonce}\r\n\r\n"
    )?;
    let verified = response(&mut socket, TIMEOUT)?;
    let given = verified["proof"].as_str().unwrap_or_default();
    ensure!(
        bool::from(proof(info, &nonce)?.as_bytes().ct_eq(given.as_bytes())),
        "Invalid control server"
    );
    let bytes = serde_json::to_vec(payload)?;
    ensure!(bytes.len() <= MAX_REQUEST, "Control message too large");
    let stream = socket.get_mut();
    write!(
        stream,
        "POST /command HTTP/1.1\r\nHost: {host}\r\nX-Chimera-Token: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        info.token,
        bytes.len()
    )?;
    stream.write_all(&bytes)?;
    let wait = match (payload["args"][0].as_str(), payload["args"][1].as_str()) {
        (Some("fix"), Some("run")) => 3600,
        (Some("@hello" | "@show" | "status"), _)
        | (Some("trial" | "tg" | "proxy" | "winws"), Some("state"))
        | (Some("fix"), Some("status")) => 8,
        _ => 600,
    };
    let mut reply = response(&mut socket, Duration::from_secs(wait))?;
    ensure!(
        reply["ok"] == true,
        "{}",
        reply["error"].as_str().unwrap_or("Control request failed")
    );
    Ok(reply["data"].take())
}
