//! Single-instance control channel. The native client authenticates the listener
//! before sending arguments: an old port may have been reused after a crash.
//! Protocol 1 clients can still speak HTTP to /hello, /api and /control.
mod commands;
mod legacy;
#[cfg(feature = "lan")]
pub(crate) mod web;
#[cfg(windows)]
mod windows;
mod wire;

use crate::Context;
use anyhow::{Context as _, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{TryRng, rngs::SysRng};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};
use tempfile::NamedTempFile;
use tokio::sync::oneshot;

const MAX_FILE: usize = 2 << 20;
const MAX_REQUEST: usize = 4 << 20; // room for base64 and the command itself
const MAX_RESPONSE: usize = 16 << 20;
const MAX_CLIENTS: usize = 16;

#[derive(Serialize, Deserialize)]
struct Discovery {
    port: u16,
    token: String,
    pid: u32,
    protocol: u32,
    version: String,
    started: u64,
    #[serde(default)]
    rust: bool,
}

fn random_key() -> Result<String> {
    let mut bytes = [0; 32];
    SysRng.try_fill_bytes(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub(crate) fn private_file(parent: &Path) -> Result<NamedTempFile> {
    #[cfg(unix)]
    let file = NamedTempFile::new_in(parent)?;
    #[cfg(windows)]
    let file = tempfile::Builder::new().make_in(parent, windows::create_private)?;
    Ok(file)
}

impl Discovery {
    fn new(port: u16) -> Result<Self> {
        Ok(Self {
            port,
            token: random_key()?,
            pid: std::process::id(),
            protocol: crate::PROTOCOL,
            version: crate::VERSION.to_string(),
            started: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)?
                .as_secs(),
            rust: true,
        })
    }

    fn write(&self, path: &Path) -> Result<()> {
        let mut file = private_file(path.parent().context("control.json")?)?;
        serde_json::to_writer(&mut file, self)?;
        file.flush()?;
        file.persist(path)?;
        Ok(())
    }

    fn read(path: &Path) -> Result<Option<Self>> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        ensure!(!path.is_symlink(), "Invalid control.json");
        let file = match options.open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let meta = file.metadata()?;
        ensure!(meta.is_file() && meta.len() <= 4096, "Invalid control.json");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // SAFETY: geteuid has no preconditions.
            ensure!(
                meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
                "Unsafe control.json permissions"
            );
        }
        let info: Self = serde_json::from_reader(file.take(4097))
            .map_err(|_| anyhow::anyhow!("Invalid control.json"))?;
        ensure!(
            info.port != 0
                && (24..=128).contains(&info.token.len())
                && info
                    .token
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
            "Invalid control.json"
        );
        Ok(Some(info))
    }

    fn connect(&self) -> Result<Option<TcpStream>> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
            Ok(socket) => Ok(Some(socket)),
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

/// Keep this guard alive for the lifetime of the app, including startup and
/// shutdown. The lock also serializes two launches before discovery is ready.
pub struct Server {
    _lock: File,
    info: Arc<Discovery>,
    path: PathBuf,
    quit: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

// Keep blocking commands on their own threads. Stop accepting requests before
// draining active work so an idle socket cannot keep the listener alive.
async fn accept_clients(
    listener: tokio::net::TcpListener,
    mut stopped: oneshot::Receiver<()>,
    context: Arc<Context>,
    info: Arc<Discovery>,
) -> Vec<JoinHandle<()>> {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    loop {
        let accepted = tokio::select! {
            biased;
            _ = &mut stopped => break,
            result = listener.accept() => result,
        };
        let Ok((socket, _)) = accepted else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        workers.retain(|w| !w.is_finished());
        if workers.len() >= MAX_CLIENTS {
            continue;
        }
        let Ok(socket) = socket.into_std() else {
            continue;
        };
        let (ctx, info) = (context.clone(), info.clone());
        if let Ok(job) = thread::Builder::new()
            .name("chimera-rpc".into())
            .spawn(move || {
                let _ = wire::serve(socket, &ctx, &info);
            })
        {
            workers.push(job);
        }
    }
    workers
}

impl Server {
    pub fn start(ctx: &Context) -> Result<Self> {
        fs::create_dir_all(&ctx.data)?;
        let lock_path = ctx.data.join(".control.lock");
        ensure!(!lock_path.is_symlink(), "Invalid control lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_path)?;
        lock.try_lock().context("Chimera is already running")?;
        let path = ctx.data.join("control.json");
        if let Some(old) = Discovery::read(&path)?
            && old.connect()?.is_some()
        {
            bail!("Chimera is already running");
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let info = Arc::new(Discovery::new(listener.local_addr()?.port())?);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()?;
        let listener = {
            let _guard = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let (quit, stopped) = oneshot::channel();
        let context = Arc::new(ctx.clone());
        let shared = info.clone();
        let worker = thread::Builder::new()
            .name("chimera-control".into())
            .spawn(move || {
                let active = runtime.block_on(accept_clients(listener, stopped, context, shared));
                for job in active {
                    let _ = job.join();
                }
            })?;
        let server = Self {
            _lock: lock,
            info,
            path,
            quit: Some(quit),
            worker: Some(worker),
        };
        server.info.write(&server.path)?;
        Ok(server)
    }

    /// Stop accepting work, then wait for in-flight calls. Keep the instance
    /// lock through any rollbacks the caller still needs to perform.
    pub fn drain(&mut self) {
        if let Some(quit) = self.quit.take() {
            let _ = quit.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.drain();
        if let Ok(Some(current)) = Discovery::read(&self.path)
            && current.pid == self.info.pid
            && current.token == self.info.token
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn offline(ctx: &Context) -> Result<Option<Value>> {
    // A disconnected socket is also possible during orderly shutdown.
    let path = ctx.data.join(".control.lock");
    ensure!(!path.is_symlink(), "Invalid control lock");
    match File::open(path) {
        Ok(lock) => lock
            .try_lock_shared()
            .context("Chimera is starting or shutting down")?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(None)
}

/// A missing owner permits an offline command. Authentication, timeouts and
/// application errors must not cause a second local execution of a mutation.
pub fn request(ctx: &Context, args: &[String]) -> Result<Option<Value>> {
    let Some(info) = Discovery::read(&ctx.data.join("control.json"))? else {
        return offline(ctx);
    };
    let Some(stream) = info.connect()? else {
        return offline(ctx);
    };
    ensure!(
        info.rust && info.protocol == crate::PROTOCOL,
        "Incompatible Chimera instance"
    );
    let began = std::time::Instant::now();
    let upload = commands::Upload::prepare(ctx, args)?;
    // Reading stdin is interactive. The server may have closed an idle
    // connection while we waited; reconnect only before sending any command.
    let stream = if began.elapsed() > Duration::from_secs(3) {
        drop(stream);
        info.connect()?.context("Chimera disconnected")?
    } else {
        stream
    };
    let result = wire::call(stream, &info, &upload.body)?;
    Ok(Some(upload.finish(result)?))
}

#[cfg(test)]
mod tests;
