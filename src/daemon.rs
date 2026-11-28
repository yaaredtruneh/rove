//! The search daemon and its client.
//!
//! Loading the model and mapping the index takes up to a few seconds; the daemon pays
//! that once and then answers each query in milliseconds. It listens on a Unix socket
//! in a private per-user folder (`/tmp/rove-UID/`), accepts only peers running as the
//! same user, and serves one request at a time: a line of JSON in, a line of JSON out.
//!
//! Clients start it on demand ([`ensure_running`]) and restart it when the `rove`
//! binary has been rebuilt, so a daemon never keeps serving old code.

#![allow(
    unsafe_code,
    reason = "locks, peer credentials and signals are libc calls; each has a SAFETY comment"
)]

use crate::{
    search::{Engine, Request, Response},
    store,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{BufRead, BufReader, IsTerminal, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, UNIX_EPOCH},
};

const MAX_REQUEST: u64 = 8192;
const MAX_RESPONSE: u64 = 2 * 1024 * 1024;
/// How long a client may take to send its request; a stalled one must not block others.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a client waits for an answer, including a reload after re-indexing.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a daemon checks that it can still be reached.
const ORPHAN_CHECK: Duration = Duration::from_secs(5);

/// The daemon's reply: exactly one of the two is set.
#[derive(Serialize, Deserialize)]
struct Envelope {
    response: Option<Response>,
    error: Option<String>,
}

fn current_uid() -> libc::uid_t {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// The socket for the data directory `dir`, in a private per-user folder. The name is a
/// hash of the directory, because macOS limits socket paths to about 100 bytes.
pub fn socket_path(dir: &Path) -> Result<PathBuf> {
    let canonical = dir
        .canonicalize()
        .context("data directory unavailable; prepare the model and index first")?;
    let uid = current_uid();
    let base = PathBuf::from(format!("/tmp/rove-{uid}"));
    match fs::create_dir(&base) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    // Another user could have created the folder first to intercept queries.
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

/// An exclusive advisory lock, held until dropped. Used so only one indexer and one
/// daemon run per data directory.
pub struct FileLock(fs::File);

impl FileLock {
    /// Takes the lock at `path`, failing at once if another process holds it.
    pub fn acquire(path: &Path) -> Result<Self> {
        ensure!(!path.is_symlink(), "lock file cannot be a symlink");
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        // SAFETY: the descriptor belongs to `file`, which is open for this call.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        ensure!(rc == 0, "another process already holds {}", path.display());
        Ok(Self(file))
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // SAFETY: the descriptor stays open until `self.0` drops, after this call.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// Deletes a file when dropped: the socket and `daemon.json` must not outlive the daemon.
struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn peer_is_current_user(stream: &UnixStream) -> Result<()> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: the descriptor is the open stream; uid and gid are valid out-pointers.
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &raw mut uid, &raw mut gid) };
    ensure!(
        rc == 0 && uid == current_uid(),
        "IPC peer is not the current user"
    );
    Ok(())
}

/// `rove daemon`: loads the engine and answers queries until killed.
pub fn serve(dir: &Path, threads: usize) -> Result<()> {
    store::private_dir(dir)?;
    let _lock = FileLock::acquire(&dir.join("daemon.lock"))?;
    let socket = socket_path(dir)?;
    // The lock proves no daemon is serving, so a leftover socket is from a crash.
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
    let _socket = RemoveOnDrop(socket.clone());
    let info = DaemonInfo {
        build: build_identity()?,
    };
    fs::write(dir.join("daemon.json"), serde_json::to_vec(&info)?)?;
    let _info = RemoveOnDrop(dir.join("daemon.json"));
    eprintln!(
        "Rove ready: {} (generation {}, cold engine load {:.1} ms)",
        socket.display(),
        engine.snapshot.generation,
        crate::elapsed_ms(load)
    );
    watch_for_orphaning(dir.to_owned(), socket);
    // One request at a time bounds inference concurrency; each query's branches still
    // run in parallel, and the OS queues waiting connections.
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => answer(&mut engine, stream),
            Err(e) => eprintln!("accept: {e}"),
        }
    }
    Ok(())
}

/// Exits once the data directory or the socket is gone: nothing can reach the daemon
/// then, and it would hold its memory forever. Temporary data directories (tests,
/// benchmarks, `scripts/stress.py`) are deleted without `rove stop`.
fn watch_for_orphaning(dir: PathBuf, socket: PathBuf) {
    std::thread::spawn(move || {
        while dir.is_dir() && socket.exists() {
            std::thread::sleep(ORPHAN_CHECK);
        }
        eprintln!("data directory or socket removed; exiting");
        let _ = fs::remove_file(&socket);
        #[allow(clippy::exit, reason = "the main thread is blocked in accept")]
        std::process::exit(0);
    });
}

/// Reads one request from `stream` and writes the envelope back. Errors go to the
/// client, never take the daemon down.
fn answer(engine: &mut Engine, mut stream: UnixStream) {
    let result = (|| -> Result<Response> {
        peer_is_current_user(&stream)?;
        stream.set_read_timeout(Some(CLIENT_TIMEOUT))?;
        stream.set_write_timeout(Some(CLIENT_TIMEOUT))?;
        let request: Request = serde_json::from_slice(&read_line(&stream, MAX_REQUEST)?)?;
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
    let written = serde_json::to_vec(&envelope)
        .map_err(anyhow::Error::from)
        .and_then(|mut bytes| {
            bytes.push(b'\n');
            Ok(stream.write_all(&bytes)?)
        });
    if let Err(e) = written {
        eprintln!("client write: {e}");
    }
}

/// One newline-terminated message of at most `max` bytes.
fn read_line(stream: &UnixStream, max: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    BufReader::new(stream.take(max + 1)).read_until(b'\n', &mut bytes)?;
    ensure!(
        bytes.len() <= max as usize && bytes.last() == Some(&b'\n'),
        "message too large or incomplete"
    );
    Ok(bytes)
}

/// Written next to the index while a daemon serves, so clients can tell whether it
/// runs the current binary.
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

/// Whether a daemon answers on `dir`'s socket.
pub fn running(dir: &Path) -> bool {
    socket_path(dir).is_ok_and(|s| UnixStream::connect(s).is_ok())
}

/// PID of the process serving the socket, from the kernel rather than a file, so
/// daemons from older builds (or with a stale daemon.json) can still be stopped.
fn peer_pid(dir: &Path) -> Option<libc::pid_t> {
    let stream = UnixStream::connect(socket_path(dir).ok()?).ok()?;
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: the descriptor is the open stream; `pid` and `len` describe a writable
    // buffer of exactly the size LOCAL_PEERPID returns.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&raw mut pid).cast(),
            &raw mut len,
        )
    };
    (rc == 0 && pid > 0).then_some(pid)
}

/// Stops the daemon for `dir`. Returns false if none was running.
pub fn stop(dir: &Path) -> Result<bool> {
    let Some(pid) = peer_pid(dir) else {
        return Ok(false);
    };
    // SAFETY: kill has no memory-safety preconditions; `pid` is the socket's peer.
    let signalled = unsafe { libc::kill(pid, libc::SIGTERM) } == 0;
    ensure!(signalled, "could not signal daemon process {pid}");
    let start = Instant::now();
    while running(dir) {
        ensure!(start.elapsed() < STOP_TIMEOUT, "daemon did not stop");
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = fs::remove_file(dir.join("daemon.json"));
    Ok(true)
}

/// Starts a background daemon for `dir` unless a current one is already serving, and
/// waits until it answers.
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
    let tty = std::io::stderr().is_terminal();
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
            let log = fs::read_to_string(&log).unwrap_or_default();
            bail!("daemon exited ({status}): {}", log.trim());
        }
        ensure!(
            start.elapsed() < STARTUP_TIMEOUT,
            "daemon did not become ready; see {}",
            log.display()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Sends one query to the running daemon for `dir`.
pub fn query(dir: &Path, request: &Request) -> Result<Response> {
    request.validate()?;
    let start = Instant::now();
    let mut stream = UnixStream::connect(socket_path(dir)?)
        .context("Rove daemon unavailable; run `rove daemon` with the same --data-dir")?;
    peer_is_current_user(&stream)?;
    stream.set_read_timeout(Some(ANSWER_TIMEOUT))?;
    stream.set_write_timeout(Some(CLIENT_TIMEOUT))?;
    let mut bytes = serde_json::to_vec(request)?;
    bytes.push(b'\n');
    ensure!(bytes.len() <= MAX_REQUEST as usize, "request too large");
    stream.write_all(&bytes)?;
    let envelope: Envelope = serde_json::from_slice(&read_line(&stream, MAX_RESPONSE)?)?;
    if let Some(error) = envelope.error {
        bail!("{error}");
    }
    let mut response = envelope.response.context("empty daemon response")?;
    ensure!(response.version == 1, "unsupported response protocol");
    response.timings.client_total_ms = Some(crate::elapsed_ms(start));
    Ok(response)
}
