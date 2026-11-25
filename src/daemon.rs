use crate::{
    search::{Engine, Request, Response},
    store,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const MAX_REQUEST: u64 = 8192;
const MAX_RESPONSE: u64 = 2 * 1024 * 1024;
#[derive(Serialize, Deserialize)]
struct Envelope {
    response: Option<Response>,
    error: Option<String>,
}
pub fn socket_path(dir: &Path) -> Result<PathBuf> {
    let canonical = dir
        .canonicalize()
        .context("data directory unavailable; prepare the model and index first")?;
    // macOS sockaddr_un paths are short; use a private, per-user short directory.
    let uid = unsafe { libc::geteuid() };
    let base = PathBuf::from(format!("/tmp/rove-{uid}"));
    match fs::create_dir(&base) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let meta = fs::symlink_metadata(&base)?;
    ensure!(
        meta.is_dir() && !meta.file_type().is_symlink() && meta.uid() == uid,
        "unsafe IPC directory"
    );
    fs::set_permissions(&base, fs::Permissions::from_mode(0o700))?;
    let identity = blake3::hash(store::path_bytes(&canonical))
        .to_hex()
        .to_string();
    Ok(base.join(format!("{}.sock", &identity[..24])))
}
pub struct FileLock(fs::File);
impl FileLock {
    pub fn acquire(path: &Path) -> Result<Self> {
        use std::os::fd::AsRawFd;
        ensure!(!path.is_symlink(), "lock file cannot be a symlink");
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        ensure!(rc == 0, "another process already holds {}", path.display());
        Ok(Self(file))
    }
}
impl Drop for FileLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}
struct SocketGuard(PathBuf);
impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn peer_is_current_user(stream: &UnixStream) -> Result<()> {
    use std::os::fd::AsRawFd;
    let (mut uid, mut gid) = (0, 0);
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
    ensure!(
        rc == 0 && uid == unsafe { libc::geteuid() },
        "IPC peer is not the current user"
    );
    Ok(())
}
pub fn serve(dir: &Path, threads: usize) -> Result<()> {
    store::private_dir(dir)?;
    let _lock = FileLock::acquire(&dir.join("daemon.lock"))?;
    let socket = socket_path(dir)?;
    if socket.exists() {
        ensure!(
            fs::symlink_metadata(&socket)?.file_type().is_socket(),
            "IPC path exists and is not a socket"
        );
        fs::remove_file(&socket)?;
    }
    let load = Instant::now();
    let mut engine = Engine::load(dir, threads)?;
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    let _guard = SocketGuard(socket.clone());
    eprintln!(
        "Rove ready: {} (generation {}, cold engine load {:.1} ms)",
        socket.display(),
        engine.snapshot.generation,
        crate::bench::elapsed(load)
    );
    // One active request bounds inference concurrency. Each query's independent branches
    // run concurrently; the OS bounds the pending socket queue. No per-client thread pool.
    for incoming in listener.incoming() {
        let mut stream = match incoming {
            Ok(s) => s,
            Err(e) => {
                eprintln!("accept: {e}");
                continue;
            }
        };
        let result = (|| -> Result<Response> {
            peer_is_current_user(&stream)?;
            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
            stream.set_write_timeout(Some(Duration::from_secs(2)))?;
            let mut bytes = Vec::new();
            BufReader::new((&stream).take(MAX_REQUEST + 1)).read_until(b'\n', &mut bytes)?;
            ensure!(
                bytes.len() <= MAX_REQUEST as usize && bytes.last() == Some(&b'\n'),
                "request too large or incomplete"
            );
            let request: Request = serde_json::from_slice(&bytes)?;
            engine.search(&request)
        })();
        let envelope = match result {
            Ok(r) => Envelope {
                response: Some(r),
                error: None,
            },
            Err(e) => Envelope {
                response: None,
                error: Some(format!("{e:#}")),
            },
        };
        let mut bytes = serde_json::to_vec(&envelope)?;
        bytes.push(b'\n');
        if let Err(e) = stream.write_all(&bytes) {
            eprintln!("client write: {e}");
        }
    }
    Ok(())
}
pub fn query(dir: &Path, request: &Request) -> Result<Response> {
    request.validate()?;
    let start = Instant::now();
    let socket = socket_path(dir)?;
    let mut stream = UnixStream::connect(socket)
        .context("Rove daemon unavailable; run `rove daemon` with the same --data-dir")?;
    peer_is_current_user(&stream)?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut bytes = serde_json::to_vec(request)?;
    bytes.push(b'\n');
    ensure!(bytes.len() <= MAX_REQUEST as usize, "request too large");
    stream.write_all(&bytes)?;
    let mut bytes = Vec::new();
    BufReader::new(stream.take(MAX_RESPONSE + 1)).read_until(b'\n', &mut bytes)?;
    ensure!(
        bytes.len() <= MAX_RESPONSE as usize && bytes.last() == Some(&b'\n'),
        "invalid daemon response size"
    );
    let envelope: Envelope = serde_json::from_slice(&bytes)?;
    if let Some(error) = envelope.error {
        anyhow::bail!("{error}");
    }
    let mut response = envelope.response.context("empty daemon response")?;
    ensure!(response.version == 1, "unsupported response protocol");
    response.timings.client_total_ms = Some(crate::bench::elapsed(start));
    Ok(response)
}
use std::os::unix::fs::FileTypeExt;
