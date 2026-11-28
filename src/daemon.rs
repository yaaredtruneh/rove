use crate::{
    search::{Engine, Request, Response},
    store,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, UNIX_EPOCH},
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
    let info = DaemonInfo {
        build: build_identity()?,
    };
    fs::write(dir.join("daemon.json"), serde_json::to_vec(&info)?)?;
    let _info_guard = SocketGuard(dir.join("daemon.json"));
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
#[derive(Serialize, Deserialize)]
struct DaemonInfo {
    build: String,
}
/// Identifies the running executable so a rebuilt or reinstalled binary replaces
/// a daemon that is still serving old code.
fn build_identity() -> Result<String> {
    let meta = fs::metadata(std::env::current_exe()?)?;
    let modified = meta.modified()?.duration_since(UNIX_EPOCH)?.as_nanos();
    Ok(format!(
        "{}:{}:{modified}",
        env!("CARGO_PKG_VERSION"),
        meta.len()
    ))
}
fn read_info(dir: &Path) -> Option<DaemonInfo> {
    serde_json::from_slice(&fs::read(dir.join("daemon.json")).ok()?).ok()
}
pub fn running(dir: &Path) -> bool {
    socket_path(dir).is_ok_and(|s| UnixStream::connect(s).is_ok())
}
/// PID of the process serving the socket, from the kernel rather than a file, so
/// daemons from older builds (or with a stale daemon.json) can still be stopped.
fn peer_pid(dir: &Path) -> Option<libc::pid_t> {
    use std::os::fd::AsRawFd;
    let stream = UnixStream::connect(socket_path(dir).ok()?).ok()?;
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&raw mut pid).cast(),
            &mut len,
        )
    };
    (rc == 0 && pid > 0).then_some(pid)
}
/// Stop the daemon for `dir`. Returns false if none was running.
pub fn stop(dir: &Path) -> Result<bool> {
    let Some(pid) = peer_pid(dir) else {
        return Ok(false);
    };
    ensure!(
        unsafe { libc::kill(pid, libc::SIGTERM) } == 0,
        "could not signal daemon process {pid}"
    );
    let start = Instant::now();
    while running(dir) {
        ensure!(
            start.elapsed() < Duration::from_secs(5),
            "daemon did not stop"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = fs::remove_file(dir.join("daemon.json"));
    Ok(true)
}
/// Start a background daemon for `dir` unless a current one is already serving.
pub fn ensure_running(dir: &Path, threads: usize) -> Result<()> {
    if running(dir) {
        if read_info(dir).is_some_and(|i| i.build == build_identity().unwrap_or_default()) {
            return Ok(());
        }
        eprintln!("Rove was rebuilt; restarting the daemon…");
        stop(dir)?;
    }
    ensure!(
        dir.join("index.sqlite3").exists(),
        "nothing indexed yet. Index a folder first, e.g.\n  rove index ~/Documents"
    );
    let log = dir.join("daemon.log");
    let tty = std::io::IsTerminal::is_terminal(&std::io::stderr());
    if tty {
        eprint!("Starting Rove (loading the model and index)…");
    }
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--data-dir")
        .arg(dir)
        .arg("--threads")
        .arg(threads.to_string())
        .arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(&log)?)
        // Own process group: Ctrl-C in the launching terminal must not stop it.
        .process_group(0)
        .spawn()?;
    let start = Instant::now();
    loop {
        if running(dir) {
            if tty {
                eprint!("\r\x1b[2K");
            }
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            // A concurrently started daemon may have won the lock.
            if running(dir) {
                return Ok(());
            }
            bail!(
                "daemon exited ({status}): {}",
                fs::read_to_string(&log).unwrap_or_default().trim()
            );
        }
        ensure!(
            start.elapsed() < Duration::from_secs(60),
            "daemon did not become ready; see {}",
            log.display()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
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
