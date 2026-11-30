//! Interactive search: results update on every keystroke, and the focused result's
//! whole document is previewed, opened at the passage that matched, with the query's
//! words highlighted. One key per action: ↑/↓ move through results (or past searches,
//! on an empty query), ⌥↑/⌥↓ or the wheel scroll the preview, ⏎ opens, ^O reveals in
//! the file manager, esc clears and then quits, ^S changes folders. Search is always
//! hybrid; the command line's `--mode` is for debugging one branch. On macOS, installed
//! apps and open browser tabs ([`crate::live`]) are listed above the files when they match.
//!
//! Queries go to the daemon from a worker thread, so typing never waits for a search.
//! Each query carries a sequence number; a response older than the one on screen is
//! dropped, and queries that pile up while one is running collapse into the newest.
//! Right after the daemon starts, its model may still be loading: results then come
//! from names and text, the screen says so, and the query is asked again shortly.

mod app;
mod draw;
mod history;

use self::{app::App, app::Step, history::History};
use crate::{
    daemon, live,
    live::Live,
    preview::Documents,
    search::{Request, Response},
};
use anyhow::Result;
use ratatui::crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyEventKind,
    },
    execute,
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

/// Redraw cadence while idle; also bounds how late a finished search appears.
const FRAME: Duration = Duration::from_millis(16);

/// Why the search screen closed.
#[derive(Debug, PartialEq)]
pub enum Exit {
    Quit,
    /// The user asked for the folder screen.
    Folders,
}

/// Runs interactive search until the user quits or asks for the folder screen.
pub fn run(dir: &Path, limit: usize) -> Result<Exit> {
    let searcher = Searcher::spawn(dir.to_owned());
    let mut documents = Documents::new(dir);
    // Started on the first keystroke, so nothing asks to read tabs before a search.
    let mut live_updates: Option<mpsc::Receiver<Live>> = None;
    let mut app = App::new(History::load(dir.join("history")), limit);
    let mut terminal = ratatui::init();
    // Dictation tools and the clipboard paste whole phrases; take them as one edit so
    // an embedded newline is never read as Enter.
    let _ = execute!(io::stdout(), EnableBracketedPaste, EnableMouseCapture);
    let outcome = (|| -> Result<Exit> {
        loop {
            if let Some(job) = app.take_search(Instant::now()) {
                searcher.jobs.send(job)?;
            }
            while let Ok((seq, response)) = searcher.results.try_recv() {
                app.receive(seq, response);
            }
            for live in live_updates.iter().flat_map(mpsc::Receiver::try_iter) {
                app.set_live(live);
            }
            app.sync_document(|hit| documents.text(hit));
            terminal.draw(|f| draw::draw(f, &mut app))?;
            if !event::poll(FRAME)? {
                continue;
            }
            let step = match event::read()? {
                Event::Paste(text) => {
                    app.paste(&text);
                    Step::Stay
                }
                Event::Key(key) if key.kind == KeyEventKind::Press => app.key(key),
                Event::Mouse(mouse) => {
                    app.mouse(mouse);
                    Step::Stay
                }
                _ => Step::Stay,
            };
            match step {
                Step::Stay => {}
                Step::Exit(exit) => return Ok(exit),
                Step::Open => app.open(),
                Step::Reveal => app.reveal(),
            }
            if live_updates.is_none() && !app.query.is_empty() {
                live_updates = Some(live::spawn());
            }
        }
    })();
    let _ = execute!(io::stdout(), DisableBracketedPaste, DisableMouseCapture);
    ratatui::restore();
    outcome
}

pub(super) type Job = (u64, Request);
type Answer = (u64, Result<Response, String>);

/// The worker thread that sends queries to the daemon.
struct Searcher {
    jobs: mpsc::Sender<Job>,
    results: mpsc::Receiver<Answer>,
}

impl Searcher {
    fn spawn(dir: PathBuf) -> Self {
        let (jobs, queue) = mpsc::channel::<Job>();
        let (done, results) = mpsc::channel::<Answer>();
        thread::spawn(move || {
            while let Ok(mut job) = queue.recv() {
                // Only the newest of the queries typed meanwhile matters.
                while let Ok(newer) = queue.try_recv() {
                    job = newer;
                }
                let answer = daemon::query(&dir, &job.1).map_err(|e| format!("{e:#}"));
                if done.send((job.0, answer)).is_err() {
                    break;
                }
            }
        });
        Self { jobs, results }
    }
}
