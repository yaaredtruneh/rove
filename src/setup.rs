//! First run in a terminal: choose which folders to index.

use anyhow::{Result, bail};
use std::{
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const SUGGESTED: &[&str] = &["Documents", "Desktop", "Downloads"];

/// Counts regular files the indexer would visit, giving up after a short budget
/// so a huge folder cannot stall the prompt. Returns (count, complete).
fn count_files(root: &Path, budget: Duration) -> (usize, bool) {
    let start = Instant::now();
    let mut count = 0;
    for entry in walkdir::WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !crate::ingest::skipped(e.file_name()))
        .flatten()
    {
        if entry.file_type().is_file() {
            count += 1;
            if count % 256 == 0 && start.elapsed() > budget {
                return (count, false);
            }
        }
    }
    (count, true)
}

fn tilde(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

fn expand(input: &str, home: &Path) -> PathBuf {
    match input.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if input == "~" => home.to_owned(),
        None => PathBuf::from(input),
    }
}

/// Asks which folders to index. `indexed` folders are listed as already chosen.
/// Returns only the newly chosen folders; empty if the user adds nothing.
pub fn choose(home: &Path, indexed: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut stderr = io::stderr();
    let mut options: Vec<(PathBuf, String, bool)> = Vec::new();
    if indexed.is_empty() {
        writeln!(
            stderr,
            "\nWelcome to Rove: find files by name, by the words inside, or by what they mean.\n\
             Everything stays on this Mac. macOS may ask to let this terminal access your folders.\n"
        )?;
    }
    let tty = io::IsTerminal::is_terminal(&stderr);
    if tty {
        eprint!("Looking at your folders…");
    }
    for name in SUGGESTED {
        let path = home.join(name);
        if path.is_dir() && !indexed.iter().any(|r| path.starts_with(r)) {
            let (n, complete) = count_files(&path, Duration::from_millis(400));
            let size = if complete {
                format!("{n} files")
            } else {
                format!("{n}+ files")
            };
            options.push((path, size, true));
        }
    }
    if tty {
        eprint!("\r\x1b[2K");
    }
    let stdin = io::stdin();
    loop {
        if !indexed.is_empty() {
            writeln!(stderr, "Already indexed:")?;
            for root in indexed {
                writeln!(stderr, "        {}", tilde(root, home))?;
            }
        }
        writeln!(stderr, "Folders to index:")?;
        for (i, (path, size, on)) in options.iter().enumerate() {
            let mark = if *on { "x" } else { " " };
            writeln!(
                stderr,
                "  {}. [{mark}] {:<28} {size}",
                i + 1,
                tilde(path, home)
            )?;
        }
        if options.is_empty() {
            writeln!(stderr, "  (none yet)")?;
        }
        write!(
            stderr,
            "Type a number to toggle, a folder path to add one, or press Enter to start.\n> "
        )?;
        stderr.flush()?;
        let mut line = String::new();
        if stdin.lock().read_line(&mut line)? == 0 {
            bail!("setup cancelled");
        }
        let input = line.trim();
        if input.is_empty() {
            let chosen: Vec<PathBuf> = options
                .into_iter()
                .filter(|(_, _, on)| *on)
                .map(|(p, _, _)| p)
                .collect();
            if chosen.is_empty() && indexed.is_empty() {
                writeln!(stderr, "\nChoose at least one folder.\n")?;
                return choose(home, indexed);
            }
            return Ok(chosen);
        }
        if let Ok(n) = input.parse::<usize>()
            && (1..=options.len()).contains(&n)
        {
            options[n - 1].2 ^= true;
        } else {
            let path = expand(input, home);
            match path.canonicalize() {
                Ok(path) if path.is_dir() => {
                    let (n, complete) = count_files(&path, Duration::from_millis(400));
                    let size = format!("{n}{} files", if complete { "" } else { "+" });
                    options.push((path, size, true));
                }
                _ => writeln!(stderr, "\nNot a folder: {input}")?,
            }
        }
        writeln!(stderr)?;
    }
}
