//! The `rove` command line. Argument definitions live here; the commands themselves
//! are in [`rove::commands`].

use anyhow::Result;
use clap::{Parser, Subcommand};
use rove::{
    bench,
    commands::{self, Output},
    daemon, eval, model,
    search::{Mode, Request},
    store,
};
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Parser)]
#[command(
    version,
    about = "Fast local filename, content, and semantic file search"
)]
struct Cli {
    /// Where the index lives [default: ~/Library/Application Support/Rove on macOS,
    /// ~/.local/share/rove on Linux]
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    /// Threads for the embedding model
    #[arg(long, global = true, default_value_t = 2,
          value_parser = clap::value_parser!(u8).range(1..=32))]
    threads: u8,
    #[command(subcommand)]
    command: Option<Cmd>,
    /// Search once and print matching paths; without it, open interactive search
    #[arg(value_name = "QUERY")]
    query: Option<String>,
    #[arg(long, value_enum, default_value_t = Mode::Hybrid)]
    mode: Mode,
    /// Only results inside this folder
    #[arg(long = "in")]
    directory: Option<PathBuf>,
    /// Only results with this extension
    #[arg(long = "type")]
    file_type: Option<String>,
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u8).range(1..=100))]
    limit: u8,
    #[arg(long, conflicts_with = "print0")]
    json: bool,
    #[arg(long, conflicts_with = "json")]
    print0: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Download the embedding model
    Model {
        #[command(subcommand)]
        action: ModelAction,
    },
    /// Index folders; with no paths, re-index the folders already chosen
    Index { paths: Vec<PathBuf> },
    /// Choose which folders to search
    Setup,
    /// Delete the index and start over (keeps the downloaded model)
    Reset {
        /// Do not ask for confirmation
        #[arg(long)]
        yes: bool,
    },
    /// Run the search daemon in the foreground (normally started automatically)
    Daemon,
    /// Stop the background daemon
    Stop,
    /// Interactive search with live results and a preview pane (same as bare `rove`)
    Tui,
    /// What is indexed, as JSON
    Status,
    /// Latency benchmarks (development)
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
    /// Search quality on a labeled suite (development)
    Evaluate {
        /// Labeled known-item suite, e.g. testdata/demo-home.queries.json; without it,
        /// the authored fixtures in tests/fixtures
        #[arg(long)]
        queries: Option<PathBuf>,
    },
    #[command(name = "__extract", hide = true)]
    Extract { path: PathBuf, output: PathBuf },
}

#[derive(Subcommand)]
enum ModelAction {
    Fetch,
}

fn run() -> Result<()> {
    let mut cli = Cli::parse();
    if let Some(Cmd::Extract { path, output }) = &cli.command {
        return commands::extract_child(path, output);
    }
    let dir = match cli.data_dir.take() {
        Some(dir) => dir,
        None => commands::default_dir()?,
    };
    let threads = usize::from(cli.threads);
    let limit = usize::from(cli.limit);
    match cli.command.take() {
        Some(command) => subcommand(command, &dir, threads, limit),
        None if cli.query.is_some() => search_once(cli, &dir, threads),
        None => commands::start(&dir, threads, limit),
    }
}

fn subcommand(command: Cmd, dir: &Path, threads: usize, limit: usize) -> Result<()> {
    match command {
        Cmd::Model {
            action: ModelAction::Fetch,
        } => {
            store::private_dir(dir)?;
            model::fetch(&dir.join("model"))?;
            eprintln!("Model ready. Next: rove index PATH...");
        }
        Cmd::Index { paths } => commands::index_command(dir, paths, threads)?,
        Cmd::Setup => {
            if commands::setup(dir, threads)? {
                commands::search_screen(dir, threads, limit)?;
            }
        }
        Cmd::Reset { yes } => commands::reset(dir, yes)?,
        Cmd::Daemon => daemon::serve(dir, threads)?,
        Cmd::Stop => {
            let was = if daemon::stop(dir)? {
                "stopped"
            } else {
                "was not running"
            };
            eprintln!("Rove daemon {was}.");
        }
        Cmd::Tui => commands::search_screen(dir, threads, limit)?,
        Cmd::Status => commands::status(dir)?,
        Cmd::Bench {
            chunks,
            runs,
            ipc,
            prepare,
            engine,
        } => {
            if prepare {
                let _lock = daemon::FileLock::acquire(&dir.join("index.lock"))?;
                bench::prepare_engine(dir, chunks, threads)?;
            } else if ipc || engine {
                bench::engine_bench(dir, runs, threads, ipc)?;
            } else {
                bench::experiment(dir, chunks, runs, threads)?;
            }
        }
        Cmd::Evaluate { queries } => match queries {
            Some(queries) => eval::run(dir, threads, &queries)?,
            None => bench::quality_engine(dir, threads)?,
        },
        Cmd::Extract { .. } => unreachable!("handled before the data directory"),
    }
    Ok(())
}

fn search_once(cli: Cli, dir: &Path, threads: usize) -> Result<()> {
    let request = Request {
        version: 1,
        query: cli.query.unwrap_or_default(),
        mode: cli.mode,
        limit: usize::from(cli.limit),
        directory: cli.directory.map(|p| p.canonicalize()).transpose()?,
        file_type: cli
            .file_type
            .map(|s| s.trim_start_matches('.').to_lowercase()),
        partial: false,
    };
    let output = match (cli.json, cli.print0) {
        (true, _) => Output::Json,
        (_, true) => Output::Nul,
        _ => Output::Lines,
    };
    commands::search(dir, threads, &request, output)
}

fn main() {
    if let Err(error) = run() {
        let broken_pipe = error
            .downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe);
        if !broken_pipe {
            eprintln!("error: {error:#}");
            std::process::exit(1);
        }
    }
}
