use crate::{
    daemon,
    search::{Hit, Mode, Request, Response, is_stopword},
};
use anyhow::Result;
use ratatui::{
    Frame,
    crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    layout::{Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    text::{Line, Span, Text},
    widgets::{Block, BorderType, List, ListItem, ListState, Paragraph, Wrap},
};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};

pub(crate) const ACCENT: Color = Color::Rgb(122, 162, 247);
pub(crate) const DIM: Color = Color::Rgb(110, 115, 135);
pub(crate) const MARK: Color = Color::Rgb(255, 214, 102);

const HISTORY_LIMIT: usize = 500;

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
    /// Remember a search as the most recent entry, without duplicates.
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

struct App {
    query: String,
    history: History,
    /// Index into history while walking it with the arrow keys.
    browsing: Option<usize>,
    mode: Mode,
    seq: u64,
    shown_seq: u64,
    results: Vec<Hit>,
    list: ListState,
    latency_ms: Option<f64>,
    status: Option<String>,
    error: Option<String>,
}
impl App {
    fn selected(&self) -> Option<&Hit> {
        self.list.selected().and_then(|i| self.results.get(i))
    }
    fn terms(&self) -> Vec<String> {
        self.query
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.chars().count() >= 2 && !is_stopword(w))
            .map(str::to_lowercase)
            .collect()
    }
}

/// Why the search screen closed.
#[derive(Debug, PartialEq)]
pub enum Exit {
    Quit,
    /// The user asked for the folder screen.
    Folders,
}

/// Interactive search: results update on every keystroke and the focused result
/// is previewed with query terms highlighted. Talks to `rove daemon`.
pub fn run(dir: &Path, limit: usize) -> Result<Exit> {
    let (jobs, job_rx) = mpsc::channel::<(u64, Request)>();
    let (done, results) = mpsc::channel::<(u64, std::result::Result<Response, String>)>();
    let worker_dir = dir.to_owned();
    thread::spawn(move || {
        while let Ok(mut job) = job_rx.recv() {
            // Skip queries superseded by later keystrokes.
            while let Ok(newer) = job_rx.try_recv() {
                job = newer;
            }
            let outcome = daemon::query(&worker_dir, &job.1).map_err(|e| format!("{e:#}"));
            if done.send((job.0, outcome)).is_err() {
                break;
            }
        }
    });

    let mut app = App {
        query: String::new(),
        history: History::load(dir.join("history")),
        browsing: None,
        mode: Mode::Hybrid,
        seq: 0,
        shown_seq: 0,
        results: Vec::new(),
        list: ListState::default(),
        latency_ms: None,
        status: None,
        error: None,
    };
    let mut terminal = ratatui::init();
    // Dictation tools and the clipboard paste whole phrases; take them as one edit
    // so an embedded newline is never read as Enter.
    let _ = ratatui::crossterm::execute!(
        std::io::stdout(),
        ratatui::crossterm::event::EnableBracketedPaste
    );
    let outcome = (|| -> Result<Exit> {
        loop {
            while let Ok((seq, outcome)) = results.try_recv() {
                if seq < app.shown_seq {
                    continue;
                }
                app.shown_seq = seq;
                match outcome {
                    Ok(r) => {
                        app.latency_ms = r.timings.client_total_ms;
                        app.results = r.results;
                        app.list.select((!app.results.is_empty()).then_some(0));
                        app.error = None;
                    }
                    Err(e) => app.error = Some(e),
                }
            }
            terminal.draw(|f| draw(f, &mut app))?;
            if !event::poll(Duration::from_millis(16))? {
                continue;
            }
            let mut changed = false;
            let key = match event::read()? {
                Event::Paste(text) => {
                    let text: String = text
                        .chars()
                        .map(|c| if c.is_control() { ' ' } else { c })
                        .collect();
                    app.query.push_str(&text);
                    app.browsing = None;
                    changed = true;
                    None
                }
                Event::Key(key) if key.kind == KeyEventKind::Press => Some(key),
                _ => None,
            };
            if let Some(key) = key {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                let editing = matches!(
                    key.code,
                    KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Esc
                ) && !(ctrl && key.code == KeyCode::Char('c'));
                if editing {
                    app.browsing = None;
                }
                match key.code {
                    KeyCode::Char('c') if ctrl => {
                        app.history.record(&app.query);
                        return Ok(Exit::Quit);
                    }
                    KeyCode::Char('s') if ctrl => return Ok(Exit::Folders),
                    KeyCode::Esc if app.query.is_empty() => return Ok(Exit::Quit),
                    KeyCode::Esc => {
                        remember_if_useful(&mut app);
                        app.query.clear();
                        changed = true;
                    }
                    KeyCode::Char('u') if ctrl => {
                        remember_if_useful(&mut app);
                        app.query.clear();
                        changed = true;
                    }
                    KeyCode::Char('w') if ctrl => {
                        let trimmed = app.query.trim_end().len();
                        let cut = app.query[..trimmed].rfind(' ').map_or(0, |i| i + 1);
                        app.query.truncate(cut);
                        changed = true;
                    }
                    KeyCode::Up if app.query.is_empty() || app.browsing.is_some() => {
                        if let Some(i) = app.history.older(app.browsing) {
                            app.browsing = Some(i);
                            app.query = app.history.entries[i].clone();
                            changed = true;
                        }
                    }
                    KeyCode::Down if app.browsing.is_some() => {
                        app.browsing = app.browsing.and_then(|i| app.history.newer(i));
                        app.query = app
                            .browsing
                            .map_or_else(String::new, |i| app.history.entries[i].clone());
                        changed = true;
                    }
                    KeyCode::Right if app.browsing.is_some() => app.browsing = None,
                    KeyCode::Up => app.list.select_previous(),
                    KeyCode::Char('p') if ctrl => app.list.select_previous(),
                    KeyCode::Down => app.list.select_next(),
                    KeyCode::Char('n') if ctrl => app.list.select_next(),
                    KeyCode::Char('o') if ctrl => reveal(&mut app),
                    KeyCode::Enter => open(&mut app),
                    KeyCode::Tab | KeyCode::BackTab => {
                        app.mode = next_mode(app.mode, key.code == KeyCode::Tab);
                        changed = true;
                    }
                    KeyCode::Backspace => {
                        app.query.pop();
                        changed = true;
                    }
                    KeyCode::Char(c) if !ctrl => {
                        app.query.push(c);
                        changed = true;
                    }
                    _ => {}
                }
            }
            if changed {
                app.seq += 1;
                app.status = None;
                if app.query.trim().is_empty() {
                    app.shown_seq = app.seq;
                    app.results.clear();
                    app.list.select(None);
                    app.latency_ms = None;
                } else {
                    jobs.send((
                        app.seq,
                        Request {
                            version: 1,
                            query: app.query.clone(),
                            mode: app.mode,
                            limit,
                            directory: None,
                            file_type: None,
                        },
                    ))?;
                }
            }
        }
    })();
    let _ = ratatui::crossterm::execute!(
        std::io::stdout(),
        ratatui::crossterm::event::DisableBracketedPaste
    );
    ratatui::restore();
    outcome
}

/// Keep a search that was abandoned only if it actually found something.
fn remember_if_useful(app: &mut App) {
    if !app.results.is_empty() {
        app.history.record(&app.query);
    }
}
fn open(app: &mut App) {
    app.history.record(&app.query);
    if let Some(hit) = app.selected() {
        let path = hit.path.clone();
        app.status = Some(match Command::new("open").arg(&path).status() {
            Ok(s) if s.success() => format!("Opened {}", file_name(&path)),
            _ => format!("Could not open {}", path.display()),
        });
    }
}
fn reveal(app: &mut App) {
    app.history.record(&app.query);
    if let Some(hit) = app.selected() {
        let path = hit.path.clone();
        let _ = Command::new("open").arg("-R").arg(&path).status();
        app.status = Some(format!("Revealed {} in Finder", file_name(&path)));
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
    let hint = app.status.clone().unwrap_or_else(|| match app.browsing {
        Some(i) => format!(
            "history {}/{}   ↑ older   ↓ newer   → keep   ⏎ open top result",
            app.history.entries.len() - i,
            app.history.entries.len()
        ),
        None if app.query.is_empty() && !app.history.entries.is_empty() => {
            "↑ history   ⇥/⇧⇥ mode   ^S folders   esc quit".into()
        }
        None if app.query.is_empty() => "type to search   ⇥/⇧⇥ mode   ^S folders   esc quit".into(),
        None => {
            "↑↓ move   ⏎ open   ^O reveal in Finder   ⇥/⇧⇥ mode   ^U clear   ^S folders   esc quit"
                .into()
        }
    });
    f.render_widget(Paragraph::new(hint).fg(DIM), footer);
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
        f.render_widget(
            Paragraph::new(e.as_str())
                .fg(Color::Red)
                .wrap(Wrap { trim: true })
                .block(block),
            area,
        );
        return;
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let width = usize::from(area.width.saturating_sub(9));
    let items: Vec<ListItem> = app
        .results
        .iter()
        .map(|hit| {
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
        })
        .collect();
    let list = List::new(items)
        .block(block)
        .highlight_style(Style::new().bg(Color::Rgb(40, 44, 62)))
        .highlight_symbol("▌");
    f.render_stateful_widget(list, area, &mut app.list);
}

fn draw_preview(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(DIM));
    let Some(hit) = app.selected() else {
        f.render_widget(block, area);
        return;
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut lines = vec![
        Line::from(file_name(&hit.path).bold().fg(ACCENT)),
        Line::from(tilde(&hit.path, home.as_deref()).fg(DIM)),
        Line::from(details(hit).fg(DIM)),
        Line::from(""),
    ];
    match &hit.excerpt {
        Some(excerpt) => {
            let terms = app.terms();
            let paragraphs: Vec<_> = excerpt
                .split("\n\n")
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .collect();
            // Start one paragraph (usually a heading) before the best-matching one.
            let best = paragraphs
                .iter()
                .enumerate()
                .max_by_key(|(i, p)| (matches(p, &terms), std::cmp::Reverse(*i)))
                .filter(|(_, p)| matches(p, &terms) > (0, 0))
                .map_or(0, |(i, _)| i);
            let first = best.saturating_sub(1);
            if first > 0 {
                lines.push(Line::from("…".fg(DIM)));
            }
            for paragraph in &paragraphs[first..] {
                lines.extend(paragraph.lines().map(|l| highlight(l, &terms)));
                lines.push(Line::from(""));
            }
            if hit.excerpt_truncated {
                lines.push(Line::from("…".fg(DIM)));
            }
        }
        None => lines.push(Line::from("No content preview (matched by name).".fg(DIM))),
    }
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block),
        area,
    );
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
/// Emphasize words in `text` that start with any query term, case-insensitively.
fn highlight<'a>(text: &'a str, terms: &[String]) -> Line<'a> {
    let mark = Style::new().fg(Color::Black).bg(MARK);
    let mut spans = Vec::new();
    let mut plain_start = 0;
    let mut i = 0;
    let bytes: Vec<(usize, char)> = text.char_indices().collect();
    while i < bytes.len() {
        if !bytes[i].1.is_alphanumeric() {
            i += 1;
            continue;
        }
        let start = bytes[i].0;
        let mut j = i;
        while j < bytes.len() && bytes[j].1.is_alphanumeric() {
            j += 1;
        }
        let end = bytes.get(j).map_or(text.len(), |b| b.0);
        let word = text[start..end].to_lowercase();
        if terms.iter().any(|t| word.starts_with(t.as_str())) {
            if plain_start < start {
                spans.push(Span::raw(&text[plain_start..start]));
            }
            spans.push(Span::styled(&text[start..end], mark));
            plain_start = end;
        }
        i = j;
    }
    if plain_start < text.len() {
        spans.push(Span::raw(&text[plain_start..]));
    }
    Line::from(spans)
}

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
        b => format!("{:.1} MB", b as f64 / 1048576.),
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
fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}
pub(crate) fn tilde(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}
/// Keep the most specific (trailing) path components that fit in `width` columns.
pub(crate) fn elide_front(path: &str, width: usize) -> String {
    if path.chars().count() <= width {
        return path.to_owned();
    }
    let mut kept = String::new();
    for part in path.rsplit('/') {
        let candidate = if kept.is_empty() {
            part.to_owned()
        } else {
            format!("{part}/{kept}")
        };
        if candidate.chars().count() + 2 > width {
            break;
        }
        kept = candidate;
    }
    if kept.is_empty() {
        let tail: String = path.chars().rev().take(width.saturating_sub(1)).collect();
        return format!("…{}", tail.chars().rev().collect::<String>());
    }
    format!("…/{kept}")
}
fn type_tag(path: &Path) -> (&'static str, Color) {
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    match ext.as_str() {
        "pdf" => ("PDF", Color::Rgb(247, 118, 142)),
        "docx" | "doc" | "pages" | "rtf" => ("DOC", Color::Rgb(122, 162, 247)),
        "md" | "markdown" | "txt" | "rst" => ("TXT", Color::Rgb(158, 206, 106)),
        "py" | "c" | "h" | "rs" | "js" | "ts" | "go" => ("CODE", Color::Rgb(187, 154, 247)),
        "png" | "jpg" | "jpeg" | "heic" | "gif" => ("IMG", Color::Rgb(224, 175, 104)),
        "app" => ("APP", Color::Rgb(125, 207, 255)),
        _ => ("FILE", DIM),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_dedupes_caps_and_walks() {
        let mut h = History {
            entries: Vec::new(),
            path: None,
        };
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
    #[test]
    fn elides_leading_path_components() {
        assert_eq!(elide_front("~/a/b", 20), "~/a/b");
        assert_eq!(
            elide_front("~/Home/Rove/testdata/demo-home/Documents/Career", 22),
            "…/Documents/Career"
        );
        assert_eq!(elide_front("~/averyveryverylongname", 8), "…ongname");
    }
    #[test]
    fn highlight_marks_prefix_matches_only() {
        let line = highlight(
            "Princeton University, B.S.E. Computer Science",
            &["princeton".into(), "comput".into()],
        );
        let marked: Vec<_> = line
            .spans
            .iter()
            .filter(|s| s.style.bg == Some(MARK))
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(marked, ["Princeton", "Computer"]);
    }
}
