//! What each `rove` command does. `main.rs` parses arguments and calls these.

use crate::{
    daemon::{self, FileLock},
    extract, ingest, model, progress,
    search::Request,
    setup, store, tui,
    ui::thousands,
    walk::Rules,
};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsString,
    fs,
    io::{self, IsTerminal, Write},
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
};

/// Where the index lives unless `--data-dir` says otherwise.
pub fn default_dir() -> Result<PathBuf> {
    Ok(home()?.join("Library/Application Support/Rove"))
}

fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os("HOME").context("HOME unavailable; provide --data-dir")?,
    ))
}

fn has_index(dir: &Path) -> bool {
    dir.join("index.sqlite3").exists()
}

/// The folders chosen in setup (or indexed with `rove index PATH`).
pub fn saved_roots(dir: &Path) -> Result<Vec<PathBuf>> {
    if !has_index(dir) {
        return Ok(Vec::new());
    }
    store::paths(&store::read(dir)?, "SELECT path FROM roots ORDER BY path")
}

/// Bare `rove`: the folder screen on first run, then search.
pub fn start(dir: &Path, threads: usize, limit: usize) -> Result<()> {
    store::private_dir(dir)?;
    if saved_roots(dir)?.is_empty() && io::stdin().is_terminal() && !setup(dir, threads)? {
        return Ok(());
    }
    search_screen(dir, threads, limit)
}

/// Interactive search, switching to the folder screen and back on Ctrl-S.
pub fn search_screen(dir: &Path, threads: usize, limit: usize) -> Result<()> {
    loop {
        daemon::ensure_running(dir, threads)?;
        match tui::run(dir, limit)? {
            tui::Exit::Quit => return Ok(()),
            tui::Exit::Folders if !setup(dir, threads)? => return Ok(()),
            tui::Exit::Folders => {}
        }
    }
}

/// Folder screen, then removal and indexing. Returns true if there is something to search.
pub fn setup(dir: &Path, threads: usize) -> Result<bool> {
    store::private_dir(dir)?;
    let home = home()?;
    let roots = saved_roots(dir)?;
    let excludes = if has_index(dir) {
        store::excludes(&store::read(dir)?)?
    } else {
        Vec::new()
    };
    let rules = Rules::new(&dir.canonicalize()?, Vec::new());
    let Some(plan) = setup::choose(&home, rules, &roots, &excludes)? else {
        return Ok(!roots.is_empty());
    };
    if !plan.changed {
        return Ok(!roots.is_empty());
    }
    store::set_excludes(dir, &plan.excludes)?;
    if !plan.remove.is_empty() {
        let _lock = FileLock::acquire(&dir.join("index.lock"))?;
        let identity = model::Lazy::new(&dir.join("model"), threads)?.identity;
        let n = ingest::remove_roots(dir, &plan.remove, &identity)?;
        eprintln!(
            "Removed {} folders ({} files) from search.",
            plan.remove.len(),
            thousands(n)
        );
    }
    if !plan.add.is_empty() || plan.excludes != excludes {
        let report = index(dir, &plan.roots, threads, Some((&home, plan.estimate)))?;
        let failed = match report.failures.len() {
            0 => String::new(),
            n => format!(
                " {n} could not be read (for example scanned PDFs or locked folders) \
                 and are found by name only; details: rove status"
            ),
        };
        eprintln!(
            "Indexed {} files in {:.1} s.{failed}",
            thousands(report.files_seen),
            report.elapsed_ms / 1000.
        );
    }
    Ok(!plan.roots.is_empty())
}

/// `rove index [PATH...]`: with no paths, re-checks the chosen folders.
pub fn index_command(dir: &Path, paths: Vec<PathBuf>, threads: usize) -> Result<()> {
    let paths = if paths.is_empty() {
        saved_roots(dir)?
    } else {
        paths
    };
    ensure!(
        !paths.is_empty(),
        "no folders chosen yet; run `rove setup` or `rove index PATH...`"
    );
    let report = index(dir, &paths, threads, None)?;
    ensure!(
        report.failures.is_empty(),
        "{} files failed; successful changes committed; prior contents retained and marked stale",
        report.failures.len()
    );
    Ok(())
}

/// Indexes `paths`, downloading the model first if needed. With `screen` (home folder,
/// estimated file count) and a terminal, shows full-screen progress; otherwise prints a
/// progress line to a terminal or a JSON report to a pipe.
pub fn index(
    dir: &Path,
    paths: &[PathBuf],
    threads: usize,
    screen: Option<(&Path, Option<usize>)>,
) -> Result<ingest::IndexReport> {
    store::private_dir(dir)?;
    let lock = FileLock::acquire(&dir.join("index.lock"))?;
    for path in paths {
        ensure!(path.is_dir(), "cannot access root {}", path.display());
    }
    if !dir.join("model/manifest.json").exists() {
        eprintln!("First run: downloading the embedding model (~130 MB, once)…");
        model::fetch(&dir.join("model"))?;
    }
    let mut model = model::Lazy::new(&dir.join("model"), threads)?;
    let tty = io::stderr().is_terminal();
    if let Some((home, estimate)) = screen
        && tty
    {
        let (dir, paths) = (dir.to_owned(), paths.to_owned());
        return progress::indexing(home, estimate, move |progress| {
            let _lock = lock;
            ingest::index(&dir, &paths, &mut model, progress)
        });
    }
    // SAFETY: setpriority only changes this process's scheduling priority.
    #[allow(unsafe_code)]
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
    let mut line = |s: &ingest::Status| {
        if tty && s.saving {
            eprint!(
                "\r\x1b[2KSaving: {} new or changed files, {} passages",
                s.changed, s.chunks
            );
        } else if tty {
            eprint!(
                "\r\x1b[2KIndexing: {} files checked, {} new or changed",
                s.checked, s.changed
            );
        }
    };
    let report = ingest::index(dir, paths, &mut model, &mut line)?;
    drop(lock);
    if tty {
        eprintln!(
            "\r\x1b[2KIndexed {} files: {} new or changed, {} removed, {} failed ({:.1} s).",
            report.files_seen,
            report.updated,
            report.removed,
            report.failures.len(),
            report.elapsed_ms / 1000.
        );
    } else {
        eprintln!("{}", serde_json::to_string_pretty(&report)?);
    }
    Ok(report)
}

/// `rove reset`: deletes the index and its derived files; the model stays.
pub fn reset(dir: &Path, yes: bool) -> Result<()> {
    if !has_index(dir) {
        eprintln!("Nothing to reset: no index in {}.", dir.display());
        return Ok(());
    }
    if !yes
        && !confirm(&format!(
            "Delete the index in {} and start over? The downloaded model is kept.",
            dir.display()
        ))?
    {
        eprintln!("Kept the index.");
        return Ok(());
    }
    daemon::stop(dir)?;
    let _lock = FileLock::acquire(&dir.join("index.lock"))?;
    for file in [
        "index.sqlite3",
        "index.sqlite3-wal",
        "index.sqlite3-shm",
        "snapshot.bin",
    ] {
        match fs::remove_file(dir.join(file)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    if dir.join("text").exists() {
        fs::remove_dir_all(dir.join("text"))?;
    }
    eprintln!("Index deleted. Run `rove` to choose folders.");
    Ok(())
}

fn confirm(question: &str) -> Result<bool> {
    ensure!(
        io::stdin().is_terminal(),
        "refusing to delete the index without confirmation; pass --yes"
    );
    eprint!("{question} [y/N] ");
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

/// `rove status`: what is indexed, as JSON.
pub fn status(dir: &Path) -> Result<()> {
    let conn = store::read(dir)?;
    let count = |table: &str| -> Result<i64> {
        Ok(conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?)
    };
    let failures: Vec<String> = conn
        .prepare("SELECT error FROM failures ORDER BY path")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let roots: Vec<serde_json::Value> = conn
        .prepare("SELECT path, indexed_at FROM roots ORDER BY path")?
        .query_map([], |r| {
            let path = store::from_bytes(r.get(0)?);
            Ok(serde_json::json!({
                "path": path.to_string_lossy(),
                "indexed_at_unix": r.get::<_, i64>(1)?,
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let status = serde_json::json!({
        "version": 1,
        "daemon_running": daemon::running(dir),
        "generation": store::get(&conn, "generation")?,
        "model": store::get(&conn, "model")?,
        "files": count("files")?,
        "chunks": count("chunks")?,
        "failures": failures,
        "roots": roots,
        "freshness": "Explicit indexing only; rerun rove index to detect changes.",
    });
    #[allow(clippy::print_stdout)]
    {
        println!("{}", serde_json::to_string_pretty(&status)?);
    }
    Ok(())
}

/// How `rove QUERY` prints results.
#[derive(Clone, Copy)]
pub enum Output {
    /// One path per line.
    Lines,
    /// NUL-separated paths, for `xargs -0`.
    Nul,
    /// The daemon's JSON response.
    Json,
}

/// `rove QUERY`: one search through the daemon, printed to stdout.
pub fn search(dir: &Path, threads: usize, request: &Request, output: Output) -> Result<()> {
    store::private_dir(dir)?;
    daemon::ensure_running(dir, threads)?;
    let response = daemon::query(dir, request)?;
    let mut out = io::stdout().lock();
    if let Output::Json = output {
        serde_json::to_writer(&mut out, &response)?;
        writeln!(out)?;
        return Ok(());
    }
    for hit in response.results {
        // Paths that are not UTF-8 travel as hex so they print byte for byte.
        let path = match hit.path_bytes_hex {
            Some(hex) => PathBuf::from(OsString::from_vec(decode_hex(&hex)?)),
            None => hit.path,
        };
        out.write_all(store::path_bytes(&path))?;
        out.write_all(if let Output::Nul = output {
            b"\0"
        } else {
            b"\n"
        })?;
    }
    Ok(())
}

fn decode_hex(hex: &str) -> Result<Vec<u8>> {
    ensure!(hex.len().is_multiple_of(2), "odd-length hex path");
    (0..hex.len())
        .step_by(2)
        .map(|i| Ok(u8::from_str_radix(&hex[i..i + 2], 16)?))
        .collect()
}

/// `rove __extract PATH OUTPUT`: the child process behind [`extract::extract_bounded`].
pub fn extract_child(path: &Path, output: &Path) -> Result<()> {
    fs::write(output, serde_json::to_vec(&extract::extract(path)?)?)?;
    Ok(())
}
