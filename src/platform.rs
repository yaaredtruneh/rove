//! Everything that differs between macOS and Linux, so the rest of Rove is the same on
//! both. Apps and browser tabs ([`crate::live`]) are macOS only and are left out on
//! Linux instead.

#![allow(
    unsafe_code,
    reason = "peer credentials, resource usage and malloc settings are libc calls; each has a \
              SAFETY comment"
)]

use std::{
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    process::Command,
};

/// Where the index lives by default, for the person whose home folder is `home`.
#[cfg(target_os = "macos")]
pub fn data_dir(home: &Path) -> PathBuf {
    home.join("Library/Application Support/Rove")
}

/// Where the index lives by default: `$XDG_DATA_HOME/rove`, else `~/.local/share/rove`.
#[cfg(target_os = "linux")]
pub fn data_dir(home: &Path) -> PathBuf {
    xdg_data_dir(home, std::env::var_os("XDG_DATA_HOME"))
}

/// The XDG rule: a relative `XDG_DATA_HOME` is invalid and ignored.
#[cfg(target_os = "linux")]
fn xdg_data_dir(home: &Path, xdg_data_home: Option<std::ffi::OsString>) -> PathBuf {
    xdg_data_home
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"))
        .join("rove")
}

/// The user id of the process on the other end of `stream`.
#[cfg(target_os = "macos")]
pub fn peer_uid(stream: &UnixStream) -> Option<libc::uid_t> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: the descriptor is the open stream; uid and gid are valid out-pointers.
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &raw mut uid, &raw mut gid) };
    (rc == 0).then_some(uid)
}

/// The process id on the other end of `stream`, from the kernel.
#[cfg(target_os = "macos")]
pub fn peer_pid(stream: &UnixStream) -> Option<libc::pid_t> {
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

#[cfg(target_os = "linux")]
fn peer_credentials(stream: &UnixStream) -> Option<libc::ucred> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the descriptor is the open stream; `credentials` and `len` describe a
    // writable buffer of exactly the size SO_PEERCRED returns.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &raw mut len,
        )
    };
    (rc == 0).then_some(credentials)
}

/// The user id of the process on the other end of `stream`.
#[cfg(target_os = "linux")]
pub fn peer_uid(stream: &UnixStream) -> Option<libc::uid_t> {
    peer_credentials(stream).map(|c| c.uid)
}

/// The process id on the other end of `stream`, from the kernel.
#[cfg(target_os = "linux")]
pub fn peer_pid(stream: &UnixStream) -> Option<libc::pid_t> {
    peer_credentials(stream)
        .map(|c| c.pid)
        .filter(|&pid| pid > 0)
}

/// Opens `path` in its default app.
pub fn open(path: &Path) -> Command {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut command = Command::new(program);
    command.arg(path);
    command
}

/// Shows `path` in the file manager: selected in Finder, or its folder on Linux, where
/// file managers have no common way to select a file.
pub fn reveal(path: &Path) -> Command {
    if cfg!(target_os = "macos") {
        let mut command = Command::new("open");
        command.arg("-R").arg(path);
        command
    } else {
        open(path.parent().unwrap_or(path))
    }
}

/// Caps glibc's malloc at two arenas. Each search runs its branches on new threads, and
/// glibc would otherwise keep a growing arena per thread, adding ~50 MB to an idle
/// daemon. macOS malloc has no per-thread arenas.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn limit_malloc_arenas() {
    // SAFETY: mallopt only changes allocator settings; it runs before any search thread.
    unsafe { libc::mallopt(libc::M_ARENA_MAX, 2) };
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn limit_malloc_arenas() {}

/// Peak resident memory of this process, in bytes.
pub fn max_rss_bytes() -> Option<i64> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage writes a complete rusage into the pointer when it returns 0,
    // and only then is the value read.
    let max_rss = unsafe {
        (libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) == 0)
            .then(|| usage.assume_init().ru_maxrss)
    }?;
    // macOS reports bytes, Linux kilobytes.
    let unit = if cfg!(target_os = "linux") { 1024 } else { 1 };
    Some(max_rss * unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_socket_peer_is_this_process_and_user() {
        let (a, _b) = UnixStream::pair().unwrap();
        // SAFETY: geteuid and getpid have no preconditions and cannot fail.
        let (uid, pid) = unsafe { (libc::geteuid(), libc::getpid()) };
        assert_eq!(peer_uid(&a), Some(uid));
        assert_eq!(peer_pid(&a), Some(pid));
    }

    #[test]
    fn peak_memory_is_at_least_a_megabyte() {
        assert!(max_rss_bytes().unwrap() > 1 << 20);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_linux_data_folder_follows_an_absolute_xdg_data_home_only() {
        let home = Path::new("/home/me");
        let rove = |xdg: Option<&str>| xdg_data_dir(home, xdg.map(Into::into));
        assert_eq!(rove(Some("/data")), Path::new("/data/rove"));
        assert_eq!(rove(None), Path::new("/home/me/.local/share/rove"));
        assert_eq!(
            rove(Some("relative")),
            Path::new("/home/me/.local/share/rove")
        );
    }
}
