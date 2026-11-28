//! Interactive search: results update on every keystroke, and the focused result's
//! whole document is previewed, opened at the passage that matched, with the query's
//! words highlighted. ↑/↓ move through results; the wheel, ⇧↑/⇧↓ and PgUp/PgDn scroll
//! the preview. Installed apps and open browser tabs ([`crate::live`]) are listed
//! above the files when they match.
//!
//! Queries go to the daemon from a worker thread, so typing never waits for a search.
//! Each query carries a sequence number; a response older than the one on screen is
//! dropped, and queries that pile up while one is running collapse into the newest.

use crate::{
    daemon,
    live::{self, Browser, Item, Live, Refusal},
    preview::{Document, Documents, highlight},
    search::{Hit, Mode, Request, Response, is_stopword},
    ui::{ACCENT, DIM, SELECTED, elide_front, file_name, tilde},
};
use anyhow::Result;
use ratatui::{
    Frame,
    crossterm::{
        event::{
            self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste,
            EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent,
            MouseEventKind,
        },
        execute,
    },
    layout::{Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    text::{Line, Span, Text},
    widgets::{Block, BorderType, List, ListItem, ListState, Paragraph, Wrap},
};
use std::{
    io,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};

const HISTORY_LIMIT: usize = 500;
/// Redraw cadence while idle; also bounds how late a finished search appears.
const FRAME: Duration = Duration::from_millis(16);
/// Rows per wheel notch or ⇧↑/⇧↓.
const SCROLL_STEP: isize = 3;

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
            while let Ok((seq, response)) = searcher.results.try_recv() {
                app.receive(seq, response);
            }
            for live in live_updates.iter().flat_map(mpsc::Receiver::try_iter) {
                app.set_live(live);
            }
            app.sync_document(|hit| documents.text(hit));
            terminal.draw(|f| draw(f, &mut app))?;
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
            if let Some(job) = app.take_search() {
                searcher.jobs.send(job)?;
            }
        }
    })();
    let _ = execute!(io::stdout(), DisableBracketedPaste, DisableMouseCapture);
    ratatui::restore();
    outcome
}

type Job = (u64, Request);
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

/// Past searches, oldest first, persisted one per line in the data directory.
struct History {
    entries: Vec<String>,
    path: Option<PathBuf>,
}

impl History {
    fn load(path: PathBuf) -> Self {
        let entries = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_owned)
            .collect();
        Self {
            entries,
            path: Some(path),
        }
    }

    /// Remembers a search as the most recent entry, without duplicates.
    fn record(&mut self, query: &str) {
        let query = query.trim();
        if query.is_empty() {
            return;
        }
        self.entries.retain(|e| e != query);
        self.entries.push(query.to_owned());
        let excess = self.entries.len().saturating_sub(HISTORY_LIMIT);
        self.entries.drain(..excess);
        if let Some(path) = &self.path {
            let _ = std::fs::write(path, self.entries.join("\n") + "\n");
        }
    }

    fn older(&self, current: Option<usize>) -> Option<usize> {
        match current {
            None => self.entries.len().checked_sub(1),
            Some(i) => Some(i.saturating_sub(1)),
        }
    }

    /// The next newer entry, or None when stepping past the newest.
    fn newer(&self, current: usize) -> Option<usize> {
        (current + 1 < self.entries.len()).then_some(current + 1)
    }
}

fn next_mode(mode: Mode, forward: bool) -> Mode {
    const ORDER: [Mode; 4] = [Mode::Hybrid, Mode::Name, Mode::Text, Mode::Semantic];
    let i = ORDER.iter().position(|m| *m == mode).unwrap_or(0);
    ORDER[if forward { (i + 1) % 4 } else { (i + 3) % 4 }]
}

/// What the screen should do after a key.
#[derive(Debug, PartialEq)]
enum Step {
    Stay,
    Exit(Exit),
    Open,
    Reveal,
}

struct App {
    query: String,
    history: History,
    /// Index into history while walking it with the arrow keys.
    browsing: Option<usize>,
    mode: Mode,
    limit: usize,
    /// The query or mode changed and a search should be sent.
    edited: bool,
    /// Sequence number of the latest query, and of the one whose results are shown.
    seq: u64,
    shown_seq: u64,
    results: Vec<Hit>,
    /// The latest apps and tabs, and those matching the query, listed above `results`.
    live: Option<Live>,
    live_hits: Vec<Item>,
    list: ListState,
    latency_ms: Option<f64>,
    status: Option<String>,
    error: Option<String>,
    /// The focused result's text, and which result and passage it was loaded for.
    document: Option<Document>,
    document_for: Option<(PathBuf, Option<usize>)>,
    /// Where the document was last drawn, for the wheel and page keys.
    preview_area: Rect,
}

impl App {
    fn new(history: History, limit: usize) -> Self {
        Self {
            query: String::new(),
            history,
            browsing: None,
            mode: Mode::Hybrid,
            limit,
            edited: false,
            seq: 0,
            shown_seq: 0,
            results: Vec::new(),
            live: None,
            live_hits: Vec::new(),
            list: ListState::default(),
            latency_ms: None,
            status: None,
            error: None,
            document: None,
            document_for: None,
            preview_area: Rect::default(),
        }
    }

    /// Loads the focused result's text when the focus or its passage changed.
    fn sync_document(&mut self, load: impl FnOnce(&Hit) -> Option<String>) {
        let wanted = self.selected().map(|h| (h.path.clone(), h.start_byte));
        if wanted == self.document_for {
            return;
        }
        self.document = self
            .selected()
            .and_then(|hit| load(hit).map(|text| Document::new(hit, text)));
        self.document_for = wanted;
    }

    fn scroll_preview(&mut self, delta: isize) {
        let height = usize::from(self.preview_area.height);
        if let Some(doc) = &mut self.document {
            doc.scroll(delta, height);
        }
    }

    fn page(&self) -> isize {
        isize::from(
            self.preview_area
                .height
                .saturating_sub(2)
                .max(1)
                .cast_signed(),
        )
    }

    /// The wheel scrolls the preview when over it, and moves through results elsewhere.
    fn mouse(&mut self, mouse: MouseEvent) {
        let over_preview = self.preview_area.x <= mouse.column;
        match mouse.kind {
            MouseEventKind::ScrollDown if over_preview => self.scroll_preview(SCROLL_STEP),
            MouseEventKind::ScrollUp if over_preview => self.scroll_preview(-SCROLL_STEP),
            MouseEventKind::ScrollDown => self.list.select_next(),
            MouseEventKind::ScrollUp => self.list.select_previous(),
            _ => {}
        }
    }

    /// The focused file, if the focus is on a file.
    fn selected(&self) -> Option<&Hit> {
        let i = self.list.selected()?.checked_sub(self.live_hits.len())?;
        self.results.get(i)
    }

    /// The focused app or tab, if the focus is on one.
    fn selected_live(&self) -> Option<&Item> {
        self.live_hits.get(self.list.selected()?)
    }

    fn set_live(&mut self, live: Live) {
        self.live = Some(live);
        self.match_live();
    }

    /// Re-matches apps and tabs against the query, keeping the focus on the same file
    /// when the number of rows above it changes.
    fn match_live(&mut self) {
        let before = (self.list.selected(), self.live_hits.len());
        self.live_hits = match (&self.live, self.mode) {
            (Some(live), Mode::Hybrid | Mode::Name) if !self.query.trim().is_empty() => {
                live.search(&self.query)
            }
            _ => Vec::new(),
        };
        let rows = self.live_hits.len() + self.results.len();
        let focus = match before {
            (Some(i), above) if i >= above => Some(i - above + self.live_hits.len()),
            (Some(i), _) => Some(i),
            (None, _) => Some(0),
        };
        self.list
            .select(focus.filter(|_| rows > 0).map(|i| i.min(rows - 1)));
    }

    /// The query's words worth highlighting.
    fn terms(&self) -> Vec<String> {
        self.query
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.chars().count() >= 2 && !is_stopword(w))
            .map(str::to_lowercase)
            .collect()
    }

    fn receive(&mut self, seq: u64, answer: Result<Response, String>) {
        if seq < self.shown_seq {
            return;
        }
        self.shown_seq = seq;
        match answer {
            Ok(r) => {
                self.latency_ms = r.timings.client_total_ms;
                self.results = r.results;
                self.list.select((!self.results.is_empty()).then_some(0));
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn paste(&mut self, text: &str) {
        let text: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        self.query.push_str(&text);
        self.browsing = None;
        self.edited = true;
    }

    fn key(&mut self, key: KeyEvent) -> Step {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let scroll = key
            .modifiers
            .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT);
        let typing = matches!(
            key.code,
            KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Esc
        );
        if typing && !(ctrl && key.code == KeyCode::Char('c')) {
            self.browsing = None;
        }
        let browsing = self.browsing.is_some();
        match key.code {
            KeyCode::Char('c') if ctrl => {
                self.history.record(&self.query);
                return Step::Exit(Exit::Quit);
            }
            KeyCode::Char('s') if ctrl => return Step::Exit(Exit::Folders),
            KeyCode::Esc if self.query.is_empty() => return Step::Exit(Exit::Quit),
            KeyCode::Esc => self.clear(),
            KeyCode::Char('u') if ctrl => self.clear(),
            KeyCode::Char('w') if ctrl => self.delete_word(),
            KeyCode::Up if scroll => self.scroll_preview(-SCROLL_STEP),
            KeyCode::Down if scroll => self.scroll_preview(SCROLL_STEP),
            KeyCode::PageUp => self.scroll_preview(-self.page()),
            KeyCode::PageDown => self.scroll_preview(self.page()),
            KeyCode::Up if self.query.is_empty() || browsing => self.history_older(),
            KeyCode::Down if browsing => self.history_newer(),
            KeyCode::Right if browsing => self.browsing = None,
            KeyCode::Up => self.list.select_previous(),
            KeyCode::Char('p') if ctrl => self.list.select_previous(),
            KeyCode::Down => self.list.select_next(),
            KeyCode::Char('n') if ctrl => self.list.select_next(),
            KeyCode::Char('o') if ctrl => return Step::Reveal,
            KeyCode::Enter => return Step::Open,
            KeyCode::Tab | KeyCode::BackTab => {
                self.mode = next_mode(self.mode, key.code == KeyCode::Tab);
                self.edited = true;
                self.match_live();
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.edited = true;
            }
            KeyCode::Char(c) if !ctrl => {
                self.query.push(c);
                self.edited = true;
            }
            _ => {}
        }
        Step::Stay
    }

    /// Clears the query, remembering it only if it found something.
    fn clear(&mut self) {
        if !self.results.is_empty() {
            self.history.record(&self.query);
        }
        self.query.clear();
        self.edited = true;
    }

    fn delete_word(&mut self) {
        let trimmed = self.query.trim_end().len();
        let cut = self.query[..trimmed].rfind(' ').map_or(0, |i| i + 1);
        self.query.truncate(cut);
        self.edited = true;
    }

    fn history_older(&mut self) {
        if let Some(i) = self.history.older(self.browsing) {
            self.browsing = Some(i);
            self.query = self.history.entries[i].clone();
            self.edited = true;
        }
    }

    fn history_newer(&mut self) {
        self.browsing = self.browsing.and_then(|i| self.history.newer(i));
        self.query = self
            .browsing
            .map_or_else(String::new, |i| self.history.entries[i].clone());
        self.edited = true;
    }

    /// The search to send after an edit. An empty query clears the results instead.
    fn take_search(&mut self) -> Option<Job> {
        if !std::mem::take(&mut self.edited) {
            return None;
        }
        self.seq += 1;
        self.status = None;
        self.match_live();
        if self.query.trim().is_empty() {
            self.shown_seq = self.seq;
            self.results.clear();
            self.list.select(None);
            self.latency_ms = None;
            return None;
        }
        let request = Request {
            version: 1,
            query: self.query.clone(),
            mode: self.mode,
            limit: self.limit,
            directory: None,
            file_type: None,
        };
        Some((self.seq, request))
    }

    fn open(&mut self) {
        self.history.record(&self.query);
        if let Some(item) = self.selected_live().cloned() {
            let verb = match item {
                Item::App { .. } => "Opened",
                Item::Tab { .. } => "Switched to",
            };
            self.status = Some(match item.activate() {
                Ok(()) => format!("{verb} {}", item.title()),
                Err(e) => format!("Could not open {}: {e:#}", item.title()),
            });
            return;
        }
        if let Some(path) = self.selected().map(|h| h.path.clone()) {
            self.status = Some(match Command::new("open").arg(&path).status() {
                Ok(s) if s.success() => format!("Opened {}", file_name(&path)),
                _ => format!("Could not open {}", path.display()),
            });
        }
    }

    fn reveal(&mut self) {
        self.history.record(&self.query);
        let path = match self.selected_live() {
            Some(Item::App { path, .. }) => Some(path.clone()),
            Some(Item::Tab { .. }) => None,
            None => self.selected().map(|h| h.path.clone()),
        };
        if let Some(path) = path {
            let _ = Command::new("open").arg("-R").arg(&path).status();
            self.status = Some(format!("Revealed {} in Finder", file_name(&path)));
        }
    }
}

fn draw(f: &mut Frame, app: &mut App) {
    let [top, body, footer] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(5),
        Constraint::Length(1),
    ])
    .areas(f.area());
    draw_input(f, app, top);
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(42), Constraint::Percentage(58)]).areas(body);
    draw_results(f, app, left);
    draw_preview(f, app, right);
    let hint = app.status.clone().unwrap_or_else(|| hint(app));
    f.render_widget(Paragraph::new(hint).fg(DIM), footer);
}

/// The footer: the keys that do something right now.
fn hint(app: &App) -> String {
    match app.browsing {
        Some(i) => format!(
            "history {}/{}   ↑ older   ↓ newer   → keep   ⏎ open top result",
            app.history.entries.len() - i,
            app.history.entries.len()
        ),
        None if app.query.is_empty() && !app.history.entries.is_empty() => {
            "↑ history   ⇥/⇧⇥ mode   ^S folders   esc quit".into()
        }
        None if app.query.is_empty() => "type to search   ⇥/⇧⇥ mode   ^S folders   esc quit".into(),
        None => "↑↓ move   ⏎ open   ^O reveal   ⇧↑↓ scroll preview   ⇥ mode   ^U clear   \
                 ^S folders   esc quit"
            .into(),
    }
}

fn draw_input(f: &mut Frame, app: &App, area: Rect) {
    let mode = match app.mode {
        Mode::Hybrid => "hybrid",
        Mode::Name => "name",
        Mode::Text => "text",
        Mode::Semantic => "semantic",
    };
    let right = match (app.latency_ms, &app.error) {
        (_, Some(_)) => " error ".to_owned(),
        (Some(ms), _) => format!(" {} results · {ms:.0} ms · {mode} ", app.results.len()),
        (None, _) => format!(" {mode} "),
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACCENT))
        .title(" Rove ".bold().fg(ACCENT))
        .title_bottom(Line::from(right.fg(DIM)).right_aligned());
    let text = if app.query.is_empty() {
        Line::from("Search files by name or content…".fg(DIM))
    } else {
        Line::from(app.query.as_str())
    };
    let inner = block.inner(area);
    f.render_widget(Paragraph::new(text).block(block), area);
    let cursor = u16::try_from(app.query.chars().count()).unwrap_or(u16::MAX);
    f.set_cursor_position((inner.x + cursor.min(inner.width.saturating_sub(1)), inner.y));
}

fn draw_results(f: &mut Frame, app: &mut App, area: Rect) {
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(DIM));
    if let Some(e) = &app.error {
        let error = Paragraph::new(e.as_str())
            .fg(Color::Red)
            .wrap(Wrap { trim: true })
            .block(block);
        f.render_widget(error, area);
        return;
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let width = usize::from(area.width.saturating_sub(9));
    let live = app
        .live_hits
        .iter()
        .map(|item| live_row(item, home.as_deref(), width));
    let files = app.results.iter().map(|hit| {
        let (tag, color) = type_tag(&hit.path);
        let parent = hit
            .path
            .parent()
            .map(|p| elide_front(&tilde(p, home.as_deref()), width));
        ListItem::new(Text::from(vec![
            Line::from(vec![
                Span::styled(format!(" {tag:<4}"), Style::new().fg(color).bold()),
                Span::raw(" "),
                Span::raw(file_name(&hit.path)).bold(),
            ]),
            Line::from(vec![
                Span::raw("      "),
                Span::raw(parent.unwrap_or_default()).fg(DIM),
            ]),
        ]))
    });
    let list = List::new(live.chain(files).collect::<Vec<_>>())
        .block(block)
        .highlight_style(Style::new().bg(SELECTED))
        .highlight_symbol("▌");
    f.render_stateful_widget(list, area, &mut app.list);
}

const APP_COLOR: Color = Color::Rgb(125, 207, 255);
const TAB_COLOR: Color = Color::Rgb(255, 158, 100);

fn live_row<'a>(item: &Item, home: Option<&Path>, width: usize) -> ListItem<'a> {
    let (tag, color, detail) = match item {
        Item::App { path, running } => {
            let folder = path.parent().map(|p| tilde(p, home)).unwrap_or_default();
            let state = if *running { "running · " } else { "" };
            ("APP", APP_COLOR, format!("{state}{folder}"))
        }
        Item::Tab { browser, url, .. } => ("TAB", TAB_COLOR, format!("{} · {url}", browser.app())),
    };
    let detail: String = detail.chars().take(width).collect();
    ListItem::new(Text::from(vec![
        Line::from(vec![
            Span::styled(format!(" {tag:<4}"), Style::new().fg(color).bold()),
            Span::raw(" "),
            Span::raw(item.title()).bold(),
        ]),
        Line::from(vec![Span::raw("      "), Span::raw(detail).fg(DIM)]),
    ]))
}

/// An app: where it is, whether it's running, and a browser's open tabs. A tab: its
/// page and browser.
fn draw_live_preview(f: &mut Frame, app: &App, item: &Item, area: Rect) {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut lines = vec![Line::from(item.title().bold().fg(ACCENT))];
    match item {
        Item::App { path, running } => {
            lines.push(Line::from(tilde(path, home.as_deref()).fg(DIM)));
            let state = if *running { "Running" } else { "Not running" };
            lines.push(Line::from(format!("Application · {state}").fg(DIM)));
            lines.push(Line::from(""));
            if let Some(browser) = Browser::from_app(&live::app_name(path))
                && *running
                && let Some(live) = &app.live
            {
                lines.extend(open_tabs(live, browser));
                lines.push(Line::from(""));
            }
            let action = if *running {
                "⏎ switch to it"
            } else {
                "⏎ open it"
            };
            lines.push(Line::from(
                format!("{action}   ^O reveal in Finder").fg(DIM),
            ));
        }
        Item::Tab { browser, url, .. } => {
            lines.push(Line::from(url.clone().fg(DIM)));
            lines.push(Line::from(format!("Open tab in {}", browser.app()).fg(DIM)));
            lines.push(Line::from(""));
            lines.push(Line::from("⏎ switch to this tab".fg(DIM)));
        }
    }
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(DIM));
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block),
        area,
    );
}

/// A running browser's tabs, or why they can't be shown.
fn open_tabs(live: &Live, browser: Browser) -> Vec<Line<'static>> {
    let name = browser.app();
    let why = match live.refusal(browser) {
        None => {
            let tabs: Vec<_> = live.tabs(browser).map(Item::title).collect();
            let mut lines = vec![Line::from(format!("{} open tabs", tabs.len()).fg(DIM))];
            lines.extend(tabs.into_iter().map(|t| Line::from(format!("  {t}"))));
            return lines;
        }
        Some(Refusal::Denied) => format!(
            "Rove isn't allowed to see {name}'s tabs. To allow it, open System Settings › \
             Privacy & Security › Automation and turn on {name} under your terminal app."
        ),
        Some(Refusal::NoAnswer) => format!(
            "Waiting for {name} to list its tabs. If macOS is asking whether your terminal \
             may control {name}, choose Allow."
        ),
        Some(Refusal::Failed(e)) => format!("Couldn't read {name}'s tabs: {e}"),
    };
    vec![Line::from(why.fg(DIM))]
}

fn draw_preview(f: &mut Frame, app: &mut App, area: Rect) {
    if let Some(item) = app.selected_live().cloned() {
        draw_live_preview(f, app, &item, area);
        return;
    }
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(DIM));
    let Some(hit) = app.selected().cloned() else {
        f.render_widget(block, area);
        return;
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let header = vec![
        Line::from(file_name(&hit.path).bold().fg(ACCENT)),
        Line::from(tilde(&hit.path, home.as_deref()).fg(DIM)),
        Line::from(details(&hit).fg(DIM)),
    ];
    let terms = app.terms();
    let inner = block.inner(area);
    let [head, _, body] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .areas(inner);
    let fallback = match &hit.excerpt {
        Some(excerpt) => excerpt_lines(excerpt, hit.excerpt_truncated, &terms),
        None => vec![Line::from("No content preview (matched by name).".fg(DIM))],
    };
    app.preview_area = body;
    let height = usize::from(body.height);
    let lines = match &mut app.document {
        Some(doc) => {
            doc.layout(usize::from(body.width.saturating_sub(2)));
            let at = format!(" {}% · ⇧↑↓ scroll ", doc.position(height));
            block = block.title_bottom(Line::from(at.fg(DIM)).right_aligned());
            Paragraph::new(doc.visible(height, &terms))
        }
        None => Paragraph::new(fallback).wrap(Wrap { trim: false }),
    };
    f.render_widget(block, area);
    f.render_widget(Paragraph::new(header).wrap(Wrap { trim: false }), head);
    f.render_widget(lines, body);
}

/// The excerpt from one paragraph (usually a heading) before the best-matching one.
fn excerpt_lines<'a>(excerpt: &'a str, truncated: bool, terms: &[String]) -> Vec<Line<'a>> {
    let paragraphs: Vec<_> = excerpt
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let best = paragraphs
        .iter()
        .enumerate()
        .max_by_key(|(i, p)| (matches(p, terms), std::cmp::Reverse(*i)))
        .filter(|(_, p)| matches(p, terms) > (0, 0))
        .map_or(0, |(i, _)| i);
    let first = best.saturating_sub(1);
    let mut lines = Vec::new();
    if first > 0 {
        lines.push(Line::from("…".fg(DIM)));
    }
    for paragraph in &paragraphs[first..] {
        lines.extend(paragraph.lines().map(|l| highlight(l, terms)));
        lines.push(Line::from(""));
    }
    if truncated {
        lines.push(Line::from("…".fg(DIM)));
    }
    lines
}

/// (distinct terms, total occurrences) of query terms that prefix words in `text`.
fn matches(text: &str, terms: &[String]) -> (usize, usize) {
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    let distinct = terms
        .iter()
        .filter(|t| words.iter().any(|w| w.starts_with(t.as_str())))
        .count();
    let total = words
        .iter()
        .filter(|w| terms.iter().any(|t| w.starts_with(t.as_str())))
        .count();
    (distinct, total)
}

/// "12 KB · 2024-03-01 · page 3 · matched by name, text".
fn details(hit: &Hit) -> String {
    let mut parts = vec![size(hit.size), date(hit.modified_unix_ms)];
    match (hit.page, hit.page_end) {
        (Some(a), Some(b)) if a != b => parts.push(format!("pages {a}–{b}")),
        (Some(a), _) => parts.push(format!("page {a}")),
        _ => {}
    }
    parts.push(format!("matched by {}", hit.matched_by.join(", ")));
    if hit.stale {
        parts.push("stale".into());
    }
    parts.join(" · ")
}

fn size(bytes: u64) -> String {
    match bytes {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.0} KB", b as f64 / 1024.),
        b => format!("{:.1} MB", b as f64 / 1_048_576.),
    }
}

/// Civil date from Unix milliseconds (UTC), without a date library.
fn date(ms: u64) -> String {
    let days = (ms / 86_400_000) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y}-{m:02}-{d:02}")
}

/// A short colored label for the result list.
fn type_tag(path: &Path) -> (&'static str, Color) {
    match crate::extract::extension(path).as_str() {
        "pdf" => ("PDF", Color::Rgb(247, 118, 142)),
        "docx" | "doc" | "pages" | "rtf" => ("DOC", ACCENT),
        "md" | "markdown" | "txt" | "rst" => ("TXT", Color::Rgb(158, 206, 106)),
        "py" | "c" | "h" | "rs" | "js" | "ts" | "go" => ("CODE", Color::Rgb(187, 154, 247)),
        "png" | "jpg" | "jpeg" | "heic" | "gif" => ("IMG", Color::Rgb(224, 175, 104)),
        "app" => ("APP", APP_COLOR),
        _ => ("FILE", DIM),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> App {
        let history = History {
            entries: Vec::new(),
            path: None,
        };
        App::new(history, 10)
    }

    fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Step {
        app.key(KeyEvent::new(code, modifiers))
    }

    fn typed(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c), KeyModifiers::NONE);
        }
    }

    #[test]
    fn history_dedupes_caps_and_walks() {
        let mut h = app().history;
        for q in ["lease", "  ", "cv", "lease"] {
            h.record(q);
        }
        assert_eq!(h.entries, ["cv", "lease"]);
        assert_eq!(h.older(None), Some(1));
        assert_eq!(h.older(Some(1)), Some(0));
        assert_eq!(h.older(Some(0)), Some(0));
        assert_eq!(h.newer(0), Some(1));
        assert_eq!(h.newer(1), None);
        for i in 0..HISTORY_LIMIT + 10 {
            h.record(&i.to_string());
        }
        assert_eq!(h.entries.len(), HISTORY_LIMIT);
        assert_eq!(h.entries.last().unwrap(), &(HISTORY_LIMIT + 9).to_string());
    }

    #[test]
    fn typing_sends_one_search_per_edit_and_empty_clears() {
        let mut app = app();
        typed(&mut app, "lease");
        let (seq, request) = app.take_search().unwrap();
        assert_eq!(
            (seq, request.query.as_str(), request.limit),
            (1, "lease", 10)
        );
        assert!(app.take_search().is_none());

        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(app.take_search().unwrap().1.mode, Mode::Name);

        press(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert!(app.take_search().is_none());
        assert_eq!(app.shown_seq, app.seq);
    }

    #[test]
    fn stale_answers_are_dropped() {
        let mut app = app();
        let response = Response {
            version: 1,
            generation: 2,
            results: Vec::new(),
            timings: crate::search::Timings::default(),
        };
        app.receive(2, Ok(response));
        app.receive(1, Err("old".into()));
        assert!(app.error.is_none());
        app.receive(3, Err("daemon gone".into()));
        assert_eq!(app.error.as_deref(), Some("daemon gone"));
    }

    #[test]
    fn keys_map_to_actions() {
        let mut app = app();
        assert_eq!(
            press(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL),
            Step::Exit(Exit::Folders)
        );
        typed(&mut app, "cv");
        assert_eq!(
            press(&mut app, KeyCode::Enter, KeyModifiers::NONE),
            Step::Open
        );
        assert_eq!(
            press(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL),
            Step::Reveal
        );
        assert_eq!(
            press(&mut app, KeyCode::Esc, KeyModifiers::NONE),
            Step::Stay
        );
        assert!(app.query.is_empty());
        assert_eq!(
            press(&mut app, KeyCode::Esc, KeyModifiers::NONE),
            Step::Exit(Exit::Quit)
        );
    }

    #[test]
    fn up_on_an_empty_query_walks_history() {
        let mut app = app();
        app.history.record("lease");
        app.history.record("cv");
        press(&mut app, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(app.query, "cv");
        press(&mut app, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(app.query, "lease");
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(app.query, "cv");
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!((app.query.as_str(), app.browsing), ("", None));
    }

    #[test]
    fn pasted_newlines_become_spaces() {
        let mut app = app();
        app.paste("written\nnotice");
        assert_eq!(app.query, "written notice");
        assert!(app.take_search().is_some());
    }

    #[test]
    fn mode_cycles_both_ways() {
        let mut m = Mode::Hybrid;
        for _ in 0..4 {
            m = next_mode(m, true);
        }
        assert_eq!(m, Mode::Hybrid);
        assert_eq!(next_mode(Mode::Hybrid, false), Mode::Semantic);
        assert_eq!(next_mode(next_mode(Mode::Text, true), false), Mode::Text);
    }

    #[test]
    fn civil_dates() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(1_709_251_200_000), "2024-03-01");
    }

    fn screen(app: &mut App) -> Vec<String> {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
        terminal.draw(|f| draw(f, app)).unwrap();
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = buffer
            .content
            .chunks(usize::from(buffer.area.width))
            .map(|row| row.iter().map(ratatui::buffer::Cell::symbol).collect())
            .collect();
        if std::env::var_os("ROVE_SHOW").is_some() {
            #[allow(clippy::print_stdout)]
            {
                println!("{}", rows.join("\n"));
            }
        }
        rows
    }

    #[test]
    fn the_preview_opens_at_the_passage_and_scrolls() {
        let text: String = (1..=60)
            .map(|i| match i {
                40 => "The tenant must give thirty days written notice.\n\n".to_owned(),
                _ => format!("Clause {i} is about something else entirely.\n\n"),
            })
            .collect::<Vec<_>>()
            .concat();
        let start = text.find("The tenant").unwrap();
        let hit: Hit = serde_json::from_value(serde_json::json!({
            "path": "/Users/me/Documents/lease.txt", "excerpt": "The tenant must give",
            "excerpt_truncated": false, "start_byte": start, "end_byte": start + 48,
            "page": null, "page_end": null, "size": 2048, "modified_unix_ms": 0,
            "content_hash": "", "stale": false, "matched_by": ["text"],
        }))
        .unwrap();
        let mut app = app();
        typed(&mut app, "tenant notice");
        app.results = vec![hit];
        app.list.select(Some(0));
        app.sync_document(|_| Some(text.clone()));

        let rows = screen(&mut app);
        let passage = rows.iter().position(|r| r.contains("The tenant")).unwrap();
        assert!(rows[passage].contains("▎ The tenant"));
        assert!(rows[passage - 2].contains("Clause 39"));
        assert!(rows.iter().any(|r| r.contains("% · ⇧↑↓ scroll")));

        press(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
        press(&mut app, KeyCode::Down, KeyModifiers::ALT);
        let rows = screen(&mut app);
        assert!(!rows.iter().any(|r| r.contains("Clause 39")));
        let wheel = |kind| MouseEvent {
            kind,
            column: app.preview_area.x + 1,
            row: app.preview_area.y,
            modifiers: KeyModifiers::NONE,
        };
        let up = wheel(MouseEventKind::ScrollUp);
        for _ in 0..40 {
            app.mouse(up);
        }
        assert!(screen(&mut app).iter().any(|r| r.contains("Clause 1 ")));
    }

    #[test]
    fn apps_and_tabs_are_listed_above_files_and_keep_the_focus_steady() {
        let mut app = app();
        typed(&mut app, "git");
        app.take_search();
        app.results = vec![
            serde_json::from_value(serde_json::json!({
                "path": "/Users/me/Projects/notes on git.md", "excerpt": null,
                "excerpt_truncated": false, "start_byte": null, "end_byte": null,
                "page": null, "page_end": null, "size": 10, "modified_unix_ms": 0,
                "content_hash": "", "stale": false, "matched_by": ["name"],
            }))
            .unwrap(),
        ];
        let apps = vec![
            Item::App {
                path: "/Applications/GitHub Desktop.app".into(),
                running: true,
            },
            Item::Tab {
                browser: Browser::Safari,
                window: 3,
                index: 2,
                title: "Pull requests".into(),
                url: "https://github.com/me/rove/pulls".into(),
            },
        ];
        app.set_live(Live::new(apps.clone()));
        let rows = screen(&mut app);
        let order: Vec<_> = ["GitHub Desktop", "Pull requests", "notes on git.md"]
            .iter()
            .map(|t| rows.iter().position(|r| r.contains(t)).unwrap())
            .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}");
        assert!(rows.iter().any(|r| r.contains("Application · Running")));

        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert!(app.selected().is_some());
        app.set_live(Live::new(apps[..1].to_vec()));
        assert_eq!(app.list.selected(), Some(1));
        assert!(app.selected().is_some(), "still on the file");

        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(app.mode, Mode::Text);
        assert!(
            app.live_hits.is_empty(),
            "apps belong to name and hybrid search"
        );
    }

    #[test]
    fn a_browser_lists_its_tabs_or_says_why_it_cant() {
        let mut app = app();
        typed(&mut app, "chrome");
        app.take_search();
        let chrome = Item::App {
            path: "/Applications/Google Chrome.app".into(),
            running: true,
        };
        let chess = Item::Tab {
            browser: Browser::Chrome,
            window: 1,
            index: 1,
            title: "Play Chess Online".into(),
            url: "https://www.chess.com/play".into(),
        };
        app.set_live(Live::new(vec![chrome.clone(), chess]));
        let rows = screen(&mut app);
        assert!(rows.iter().any(|r| r.contains("1 open tabs")));
        assert!(rows.iter().any(|r| r.contains("  Play Chess Online")));

        let denied = [(Browser::Chrome, Refusal::Denied)].into();
        app.set_live(Live::new(vec![chrome]).refused(denied));
        let rows = screen(&mut app).concat();
        assert!(
            rows.contains("isn't allowed to see Google Chrome's tabs"),
            "{rows}"
        );
    }

    #[test]
    fn the_excerpt_starts_just_before_the_best_paragraph() {
        let excerpt = "Intro\n\n# Terms\n\nThe lease ends in May.\n\nOther";
        let lines = excerpt_lines(excerpt, false, &["lease".into()]);
        let text: Vec<String> = lines.iter().map(ToString::to_string).collect();
        assert_eq!(text[..3], ["…", "# Terms", ""]);
        assert_eq!(text[3], "The lease ends in May.");
    }
}
