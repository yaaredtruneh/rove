use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use rove::{
    daemon, ingest, model,
    search::{Mode, Request},
    store,
};
use std::{
    fs,
    io::{self, Write},
    os::unix::ffi::OsStringExt,
    path::PathBuf,
};

#[derive(Parser)]
#[command(
    version,
    about = "Fast local filename, content, and semantic file search"
)]
struct Cli {
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[arg(long,global=true,default_value_t=2,value_parser=clap::value_parser!(u8).range(1..=32))]
    threads: u8,
    #[command(subcommand)]
    command: Option<Cmd>,
    #[arg(value_name = "QUERY")]
    query: Option<String>,
    #[arg(long,value_enum,default_value_t=Mode::Hybrid)]
    mode: Mode,
    #[arg(long = "in")]
    directory: Option<PathBuf>,
    #[arg(long = "type")]
    file_type: Option<String>,
    #[arg(long,default_value_t=10,value_parser=clap::value_parser!(u8).range(1..=100))]
    limit: u8,
    #[arg(long, conflicts_with = "print0")]
    json: bool,
    #[arg(long, conflicts_with = "json")]
    print0: bool,
}
#[derive(Subcommand)]
enum Cmd {
    Model {
        #[command(subcommand)]
        action: ModelAction,
    },
    /// Index folders; with no paths, re-index the folders already chosen
    Index {
        paths: Vec<PathBuf>,
    },
    /// Choose more folders to index
    Setup,
    /// Run the search daemon in the foreground (normally started automatically)
    Daemon,
    /// Stop the background daemon
    Stop,
    /// Interactive search with live results and a preview pane (same as bare `rove`)
    Tui,
    Status,
    Bench {
        #[arg(long, default_value_t = 10000)]
        chunks: usize,
        #[arg(long, default_value_t = 200)]
        runs: usize,
        #[arg(long)]
        ipc: bool,
        #[arg(long)]
        prepare: bool,
        #[arg(long)]
        engine: bool,
    },
    Evaluate {
        #[arg(long, conflicts_with = "queries")]
        direct: bool,
        /// Labeled known-item suite, e.g. testdata/demo-home.queries.json
        #[arg(long)]
        queries: Option<PathBuf>,
    },
    #[command(name = "__extract", hide = true)]
    Extract {
        path: PathBuf,
        output: PathBuf,
    },
}
#[derive(Subcommand)]
enum ModelAction {
    Fetch,
}
fn default_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME unavailable; provide --data-dir")?;
    Ok(PathBuf::from(home).join("Library/Application Support/Rove"))
}
fn saved_roots(dir: &std::path::Path) -> Result<Vec<PathBuf>> {
    if !dir.join("index.sqlite3").exists() {
        return Ok(Vec::new());
    }
    let conn = store::read(dir)?;
    let mut stmt = conn.prepare("SELECT path FROM roots ORDER BY path")?;
    let roots = stmt
        .query_map([], |r| r.get::<_, Vec<u8>>(0))?
        .map(|r| r.map(store::from_bytes))
        .collect::<rusqlite::Result<_>>()?;
    Ok(roots)
}

/// Returns false if the user chose nothing new.
fn setup(dir: &std::path::Path, threads: usize) -> Result<bool> {
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME unavailable")?);
    let chosen = rove::setup::choose(&home, &saved_roots(dir)?)?;
    if chosen.is_empty() {
        return Ok(false);
    }
    index(dir, &chosen, threads)?;
    Ok(true)
}

fn index(dir: &std::path::Path, paths: &[PathBuf], threads: usize) -> Result<ingest::IndexReport> {
    store::private_dir(dir)?;
    let _lock = daemon::FileLock::acquire(&dir.join("index.lock"))?;
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
    for path in paths {
        ensure!(path.is_dir(), "cannot access root {}", path.display());
    }
    if !dir.join("model/manifest.json").exists() {
        eprintln!("First run: downloading the embedding model (~130 MB, once)…");
        model::fetch(&dir.join("model"))?;
    }
    let mut model = model::Lazy::new(&dir.join("model"), threads)?;
    let report = ingest::index(dir, paths, &mut model)?;
    if io::IsTerminal::is_terminal(&io::stderr()) {
        eprintln!(
            "Indexed {} files: {} new or changed, {} removed, {} failed ({:.1} s).",
            report.files_seen,
            report.updated,
            report.removed,
            report.failures.len(),
            report.elapsed_ms / 1000.
        );
        if !report.failures.is_empty() {
            eprintln!(
                "Files that failed (for example scanned PDFs without text) are still found by name. \
                 Details: rove status"
            );
        }
    } else {
        eprintln!("{}", serde_json::to_string_pretty(&report)?);
    }
    Ok(report)
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    if let Some(Cmd::Extract { path, output }) = &cli.command {
        let extracted = ingest::extract(path)?;
        fs::write(output, serde_json::to_vec(&extracted)?)?;
        return Ok(());
    }
    let dir = match cli.data_dir {
        Some(dir) => dir,
        None => default_dir()?,
    };
    let threads = usize::from(cli.threads);
    match cli.command {
        Some(Cmd::Model {
            action: ModelAction::Fetch,
        }) => {
            store::private_dir(&dir)?;
            model::fetch(&dir.join("model"))?;
            eprintln!("Model ready. Next: rove index PATH...");
        }
        Some(Cmd::Index { paths }) => {
            let paths = if paths.is_empty() {
                saved_roots(&dir)?
            } else {
                paths
            };
            ensure!(
                !paths.is_empty(),
                "no folders chosen yet; run `rove setup` or `rove index PATH...`"
            );
            let report = index(&dir, &paths, threads)?;
            ensure!(
                report.failures.is_empty(),
                "{} files failed; successful changes committed; prior contents retained and marked stale",
                report.failures.len()
            );
        }
        Some(Cmd::Setup) => {
            if setup(&dir, threads)? {
                eprintln!("Next: rove");
            }
        }
        Some(Cmd::Daemon) => daemon::serve(&dir, threads)?,
        Some(Cmd::Stop) => {
            if daemon::stop(&dir)? {
                eprintln!("Rove daemon stopped.");
            } else {
                eprintln!("Rove daemon was not running.");
            }
        }
        Some(Cmd::Tui) => {
            daemon::ensure_running(&dir, threads)?;
            rove::tui::run(&dir, cli.limit.into())?;
        }
        Some(Cmd::Status) => {
            let conn = store::read(&dir)?;
            let files: i64 = conn.query_row("SELECT count(*) FROM files", [], |r| r.get(0))?;
            let chunks: i64 = conn.query_row("SELECT count(*) FROM chunks", [], |r| r.get(0))?;
            let failures: Vec<String> = {
                let mut stmt = conn.prepare("SELECT error FROM failures ORDER BY path")?;
                stmt.query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?
            };
            let roots: Vec<serde_json::Value> = {
                let mut stmt = conn.prepare("SELECT path,indexed_at FROM roots ORDER BY path")?;
                stmt.query_map([],|r|{let bytes:Vec<u8>=r.get(0)?;let timestamp:i64=r.get(1)?;Ok(serde_json::json!({"path":store::from_bytes(bytes).to_string_lossy(),"indexed_at_unix":timestamp}))})?.collect::<rusqlite::Result<_>>()?
            };
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &serde_json::json!({"version":1,"daemon_running":daemon::running(&dir),"generation":store::get(&conn,"generation")?,"model":store::get(&conn,"model")?,"files":files,"chunks":chunks,"failures":failures,"roots":roots,"freshness":"Explicit indexing only; rerun rove index to detect changes."})
                )?
            );
        }
        Some(Cmd::Bench {
            chunks,
            runs,
            ipc,
            prepare,
            engine,
        }) => {
            if prepare {
                let _lock = daemon::FileLock::acquire(&dir.join("index.lock"))?;
                rove::bench::prepare_engine(&dir, chunks, threads)?;
            } else if ipc || engine {
                rove::bench::engine_bench(&dir, runs, threads, ipc)?;
            } else {
                rove::bench::experiment(&dir, chunks, runs, threads)?;
            }
        }
        Some(Cmd::Evaluate { direct, queries }) => {
            if let Some(queries) = queries {
                rove::eval::run(&dir, threads, &queries)?;
            } else if direct {
                rove::bench::quality_direct(&dir, threads)?;
            } else {
                rove::bench::quality_engine(&dir, threads)?;
            }
        }
        Some(Cmd::Extract { .. }) => unreachable!(),
        None => {
            store::private_dir(&dir)?;
            if cli.query.is_none()
                && saved_roots(&dir)?.is_empty()
                && io::IsTerminal::is_terminal(&io::stdin())
                && !setup(&dir, threads)?
            {
                return Ok(());
            }
            daemon::ensure_running(&dir, threads)?;
            let Some(query) = cli.query else {
                return rove::tui::run(&dir, cli.limit.into());
            };
            let request = Request {
                version: 1,
                query,
                mode: cli.mode,
                limit: cli.limit.into(),
                directory: cli.directory.map(|p| p.canonicalize()).transpose()?,
                file_type: cli
                    .file_type
                    .map(|s| s.trim_start_matches('.').to_lowercase()),
            };
            let response = daemon::query(&dir, &request)?;
            let stdout = io::stdout();
            let mut out = stdout.lock();
            if cli.json {
                serde_json::to_writer(&mut out, &response)?;
                writeln!(out)?;
            } else {
                for hit in response.results {
                    let path = if let Some(hex) = hit.path_bytes_hex {
                        let bytes = (0..hex.len())
                            .step_by(2)
                            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
                            .collect::<std::result::Result<Vec<_>, _>>()?;
                        PathBuf::from(std::ffi::OsString::from_vec(bytes))
                    } else {
                        hit.path
                    };
                    out.write_all(store::path_bytes(&path))?;
                    out.write_all(if cli.print0 { b"\0" } else { b"\n" })?;
                }
            }
        }
    }
    Ok(())
}
fn main() {
    if let Err(error) = run() {
        if error
            .downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
        {
            return;
        }
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}
