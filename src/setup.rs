//! Full-screen folder setup and indexing progress.

use crate::{
    ingest::Status,
    tui::{ACCENT, DIM, MARK, elide_front, tilde},
};
use anyhow::Result;
use ratatui::{
    Frame,
    crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    layout::{Constraint, Layout, Margin, Rect},
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Gauge, List, ListItem, ListState, Padding, Paragraph, Wrap},
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const SUGGESTED: &[&str] = &["Documents", "Desktop", "Downloads"];
const REMOVE: Color = Color::Rgb(247, 118, 142);
const SELECTED: Color = Color::Rgb(40, 44, 62);

/// What the user chose: folders to start and stop searching.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub add: Vec<PathBuf>,
    pub remove: Vec<PathBuf>,
    /// Files in the added folders, when every count finished.
    pub estimate: Option<usize>,
}

#[derive(Debug)]
struct Entry {
    path: PathBuf,
    indexed: bool,
    on: bool,
    /// (files, complete); None while counting.
    count: Option<(usize, bool)>,
}

#[derive(PartialEq)]
enum Focus {
    Folders,
    Browse,
}

struct Browser {
    dir: PathBuf,
    children: Vec<PathBuf>,
    filter: String,
    list: ListState,
}
impl Browser {
    fn open(dir: PathBuf) -> Self {
        let mut children: Vec<PathBuf> = fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter(|e| !crate::ingest::skipped(&e.file_name()))
            .map(|e| e.path())
            .collect();
        children.sort_by_key(|p| name(p).to_lowercase());
        let mut list = ListState::default();
        list.select((!children.is_empty()).then_some(0));
        Self {
            dir,
            children,
            filter: String::new(),
            list,
        }
    }
    fn visible(&self) -> Vec<&PathBuf> {
        let filter = self.filter.to_lowercase();
        self.children
            .iter()
            .filter(|p| name(p).to_lowercase().contains(&filter))
            .collect()
    }
    fn selected(&self) -> Option<PathBuf> {
        self.list
            .selected()
            .and_then(|i| self.visible().get(i).map(|p| (*p).clone()))
    }
    fn refilter(&mut self) {
        let n = self.visible().len();
        self.list.select((n > 0).then_some(0));
    }
}

struct App {
    home: PathBuf,
    entries: Vec<Entry>,
    list: ListState,
    browser: Browser,
    focus: Focus,
    first_run: bool,
    counts: mpsc::Receiver<(PathBuf, usize, bool)>,
    count_tx: mpsc::Sender<(PathBuf, usize, bool)>,
    note: Option<String>,
}

enum Outcome {
    Continue,
    Done,
    Cancel,
}

impl App {
    fn new(home: &Path, indexed: &[PathBuf]) -> Self {
        let first_run = indexed.is_empty();
        let mut entries: Vec<Entry> = indexed
            .iter()
            .map(|p| Entry {
                path: p.clone(),
                indexed: true,
                on: true,
                count: None,
            })
            .collect();
        for name in SUGGESTED {
            let path = home.join(name);
            if path.is_dir() && !indexed.iter().any(|r| path.starts_with(r)) {
                entries.push(Entry {
                    path,
                    indexed: false,
                    on: first_run,
                    count: None,
                });
            }
        }
        let (count_tx, counts) = mpsc::channel();
        let mut list = ListState::default();
        list.select((!entries.is_empty()).then_some(0));
        let app = Self {
            home: home.to_owned(),
            entries,
            list,
            browser: Browser::open(home.to_owned()),
            focus: Focus::Folders,
            first_run,
            counts,
            count_tx,
            note: None,
        };
        for e in &app.entries {
            app.count(&e.path);
        }
        app
    }

    fn count(&self, path: &Path) {
        let tx = self.count_tx.clone();
        let path = path.to_owned();
        thread::spawn(move || {
            let (n, complete) = count_files(&path, Duration::from_secs(2));
            let _ = tx.send((path, n, complete));
        });
    }

    fn add(&mut self, path: PathBuf) {
        if let Some(i) = self.entries.iter().position(|e| e.path == path) {
            self.entries[i].on = true;
            self.list.select(Some(i));
        } else if let Some(parent) = self
            .entries
            .iter()
            .find(|e| e.on && path.starts_with(&e.path))
        {
            self.note = Some(format!(
                "{} is already inside {}",
                name(&path),
                tilde(&parent.path, Some(&self.home))
            ));
            return;
        } else {
            self.count(&path);
            self.entries.push(Entry {
                path,
                indexed: false,
                on: true,
                count: None,
            });
            self.list.select(Some(self.entries.len() - 1));
        }
        self.focus = Focus::Folders;
    }

    fn plan(&self) -> Plan {
        let new = || self.entries.iter().filter(|e| e.on && !e.indexed);
        Plan {
            add: new().map(|e| e.path.clone()).collect(),
            remove: self
                .entries
                .iter()
                .filter(|e| !e.on && e.indexed)
                .map(|e| e.path.clone())
                .collect(),
            estimate: new().map(|e| e.count.filter(|c| c.1).map(|c| c.0)).sum(),
        }
    }

    fn key(&mut self, key: KeyEvent) -> Outcome {
        self.note = None;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            return Outcome::Cancel;
        }
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = match self.focus {
                    Focus::Folders => Focus::Browse,
                    Focus::Browse => Focus::Folders,
                };
                return Outcome::Continue;
            }
            KeyCode::Esc if self.focus == Focus::Browse && !self.browser.filter.is_empty() => {
                self.browser.filter.clear();
                self.browser.refilter();
                return Outcome::Continue;
            }
            KeyCode::Esc => return Outcome::Cancel,
            _ => {}
        }
        match self.focus {
            Focus::Folders => match key.code {
                KeyCode::Up => self.list.select_previous(),
                KeyCode::Down => self.list.select_next(),
                KeyCode::Char(' ') => {
                    if let Some(e) = self.list.selected().and_then(|i| self.entries.get_mut(i)) {
                        e.on ^= true;
                    }
                }
                KeyCode::Right | KeyCode::Char('a') => self.focus = Focus::Browse,
                KeyCode::Enter => {
                    if self.entries.iter().any(|e| e.on) {
                        return Outcome::Done;
                    }
                    self.note = Some("Choose at least one folder to search.".into());
                }
                _ => {}
            },
            Focus::Browse => match key.code {
                KeyCode::Up => self.browser.list.select_previous(),
                KeyCode::Down => self.browser.list.select_next(),
                KeyCode::Right => {
                    if let Some(dir) = self.browser.selected() {
                        self.browser = Browser::open(dir);
                    }
                }
                KeyCode::Left => self.up(),
                KeyCode::Backspace if self.browser.filter.is_empty() => self.up(),
                KeyCode::Backspace => {
                    self.browser.filter.pop();
                    self.browser.refilter();
                }
                KeyCode::Enter => {
                    if let Some(dir) = self.browser.selected() {
                        self.add(dir);
                    }
                }
                KeyCode::Char('.') if self.browser.filter.is_empty() => {
                    let dir = self.browser.dir.clone();
                    self.add(dir);
                }
                KeyCode::Char(c) if !ctrl => {
                    self.browser.filter.push(c);
                    self.browser.refilter();
                }
                _ => {}
            },
        }
        Outcome::Continue
    }

    fn up(&mut self) {
        if let Some(parent) = self.browser.dir.parent() {
            let from = self.browser.dir.clone();
            self.browser = Browser::open(parent.to_owned());
            if let Some(i) = self.browser.visible().iter().position(|p| **p == from) {
                self.browser.list.select(Some(i));
            }
        }
    }
}

/// Counts regular files the indexer would visit, giving up after `budget` so a huge
/// folder cannot stall setup. Returns (count, complete).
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

fn name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into(),
    )
}

/// 12345 → "12,345".
pub fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn header(f: &mut Frame, area: Rect, title: &str, text: Vec<Line>) {
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACCENT))
        .title(Line::from(vec![
            " Rove ".bold().fg(ACCENT),
            format!("· {title} ").fg(DIM),
        ]))
        .padding(Padding::horizontal(1));
    f.render_widget(
        Paragraph::new(text).wrap(Wrap { trim: true }).block(block),
        area,
    );
}

fn panel(title: &str, focused: bool) -> Block<'_> {
    let color = if focused { ACCENT } else { DIM };
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(color))
        .title(Span::styled(
            format!(" {title} "),
            Style::new().fg(color).bold(),
        ))
}

fn draw(f: &mut Frame, app: &mut App) {
    let [top, body, summary, footer] = Layout::vertical([
        Constraint::Length(4),
        Constraint::Min(6),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(f.area());
    let intro = if app.first_run {
        "Choose the folders Rove should search. It finds files by name, by the words inside, or by what they mean."
    } else {
        "Add or remove folders. Unticked indexed folders are removed from search."
    };
    header(
        f,
        top,
        "Folders",
        vec![
            Line::from(intro),
            Line::from("Everything stays on this Mac.".fg(DIM)),
        ],
    );
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(body);
    draw_folders(f, app, left);
    draw_browser(f, app, right);

    let plan = app.plan();
    let files: usize = app
        .entries
        .iter()
        .filter(|e| e.on)
        .filter_map(|e| e.count.map(|c| c.0))
        .sum();
    let mut parts = vec![Span::raw(format!(
        " {} folders · {} files",
        app.entries.iter().filter(|e| e.on).count(),
        thousands(files)
    ))];
    if !plan.add.is_empty() {
        parts.push(format!(" · {} to index", plan.add.len()).fg(ACCENT));
    }
    if !plan.remove.is_empty() {
        parts.push(format!(" · {} to remove", plan.remove.len()).fg(REMOVE));
    }
    if let Some(note) = &app.note {
        parts = vec![format!(" {note}").fg(MARK)];
    }
    f.render_widget(Paragraph::new(Line::from(parts)), summary);
    let keys = match app.focus {
        Focus::Folders => {
            " ↑↓ move   space tick/untick   ⇥ browse to add a folder   ⏎ start   esc cancel"
        }
        Focus::Browse => {
            " ↑↓ move   → open   ← back   type to filter   ⏎ add highlighted   . add this folder   ⇥ list"
        }
    };
    f.render_widget(Paragraph::new(keys).fg(DIM), footer);
}

fn draw_folders(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Focus::Folders;
    let width = usize::from(area.width.saturating_sub(32)).max(10);
    let items: Vec<ListItem> = app
        .entries
        .iter()
        .map(|e| {
            let (mark, mark_style) = if e.on {
                ("✓", Style::new().fg(ACCENT).bold())
            } else {
                (" ", Style::new())
            };
            let path = elide_front(&tilde(&e.path, Some(&app.home)), width);
            let count = match e.count {
                None => "counting…".to_owned(),
                Some((n, true)) => format!("{} files", thousands(n)),
                Some((n, false)) => format!("{}+ files", thousands(n)),
            };
            let state = match (e.indexed, e.on) {
                (true, true) => "indexed".fg(DIM),
                (true, false) => "remove".fg(REMOVE).bold(),
                (false, true) => "new".fg(ACCENT).bold(),
                (false, false) => "".into(),
            };
            let path_style = if e.on {
                Style::new().bold()
            } else {
                Style::new().fg(DIM)
            };
            ListItem::new(Line::from(vec![
                Span::raw(" ["),
                Span::styled(mark, mark_style),
                Span::raw("] "),
                Span::styled(format!("{path:<width$}"), path_style),
                format!(" {count:>13} ").fg(DIM),
                state,
            ]))
        })
        .collect();
    let list = List::new(items)
        .block(panel("Folders to search", focused))
        .highlight_style(Style::new().bg(if focused { SELECTED } else { Color::Reset }))
        .highlight_symbol("▌");
    f.render_stateful_widget(list, area, &mut app.list);
}

fn draw_browser(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Focus::Browse;
    let dir = tilde(&app.browser.dir, Some(&app.home));
    let title = elide_front(&dir, usize::from(area.width.saturating_sub(6)));
    let mut block = panel(&title, focused);
    if !app.browser.filter.is_empty() {
        block = block.title_bottom(Line::from(
            format!(" filter: {} ", app.browser.filter).fg(MARK),
        ));
    }
    let chosen: Vec<&Path> = app
        .entries
        .iter()
        .filter(|e| e.on)
        .map(|e| e.path.as_path())
        .collect();
    let items: Vec<ListItem> = app
        .browser
        .visible()
        .into_iter()
        .map(|p| {
            let line = if chosen.iter().any(|c| p.starts_with(c)) {
                Line::from(vec![" ▸ ".fg(DIM), name(p).fg(ACCENT), " ✓".fg(ACCENT)])
            } else {
                Line::from(vec![" ▸ ".fg(DIM), Span::raw(name(p))])
            };
            ListItem::new(line)
        })
        .collect();
    let empty = items.is_empty();
    let list = List::new(items)
        .block(block)
        .highlight_style(Style::new().bg(if focused { SELECTED } else { Color::Reset }))
        .highlight_symbol("▌");
    f.render_stateful_widget(list, area, &mut app.browser.list);
    if empty {
        f.render_widget(
            Paragraph::new("No folders here".fg(DIM)),
            area.inner(Margin::new(2, 1)),
        );
    }
}

/// Shows the folder screen. Returns None if the user cancels.
pub fn choose(home: &Path, indexed: &[PathBuf]) -> Result<Option<Plan>> {
    let mut app = App::new(home, indexed);
    let mut terminal = ratatui::init();
    let outcome = (|| -> Result<Option<Plan>> {
        loop {
            while let Ok((path, n, complete)) = app.counts.try_recv() {
                if let Some(e) = app.entries.iter_mut().find(|e| e.path == path) {
                    e.count = Some((n, complete));
                }
            }
            terminal.draw(|f| draw(f, &mut app))?;
            if !event::poll(Duration::from_millis(50))? {
                continue;
            }
            if let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                match app.key(key) {
                    Outcome::Continue => {}
                    Outcome::Done => return Ok(Some(app.plan())),
                    Outcome::Cancel => return Ok(None),
                }
            }
        }
    })();
    ratatui::restore();
    outcome
}

/// Runs `job` on a worker thread while showing its indexing progress full screen.
pub fn indexing<T: Send + 'static>(
    home: &Path,
    estimate: Option<usize>,
    job: impl FnOnce(&mut dyn FnMut(&Status)) -> Result<T> + Send + 'static,
) -> Result<T> {
    let (status_tx, status) = mpsc::channel::<Status>();
    let worker = thread::spawn(move || {
        job(&mut |s: &Status| {
            let _ = status_tx.send(s.clone());
        })
    });
    let started = Instant::now();
    let mut current = Status::default();
    let mut terminal = ratatui::init();
    let drawn = (|| -> Result<()> {
        while !worker.is_finished() {
            while let Ok(s) = status.try_recv() {
                current = s;
            }
            terminal.draw(|f| draw_indexing(f, home, &current, estimate, started.elapsed()))?;
            if event::poll(Duration::from_millis(100))?
                && let Event::Key(key) = event::read()?
                && key.modifiers.contains(KeyModifiers::CONTROL)
                && key.code == KeyCode::Char('c')
            {
                ratatui::restore();
                eprintln!(
                    "Indexing stopped. Files indexed so far stay searchable; run `rove index` to finish."
                );
                std::process::exit(130);
            }
        }
        Ok(())
    })();
    ratatui::restore();
    drawn?;
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("indexing thread panicked"))?
}

fn draw_indexing(
    f: &mut Frame,
    home: &Path,
    s: &Status,
    estimate: Option<usize>,
    elapsed: Duration,
) {
    let [top, body, footer] = Layout::vertical([
        Constraint::Length(4),
        Constraint::Length(9),
        Constraint::Length(1),
    ])
    .areas(f.area());
    header(
        f,
        top,
        "Indexing",
        vec![
            Line::from("Reading your files and learning what they are about."),
            Line::from("Search opens as soon as this finishes.".fg(DIM)),
        ],
    );
    let block = panel("Progress", true).padding(Padding::new(1, 1, 1, 0));
    let inner = block.inner(body);
    f.render_widget(block, body);
    let [gauge, counts, timing, current] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(2),
    ])
    .areas(inner);
    let ratio = estimate
        .filter(|&n| n > 0)
        .map(|n| (s.checked as f64 / n as f64).min(1.0));
    let label = match (s.saving, ratio) {
        (true, _) => "Saving…".to_owned(),
        (false, Some(r)) => format!("{:.0}%", r * 100.0),
        (false, None) => format!("{} files", thousands(s.checked)),
    };
    f.render_widget(
        Gauge::default()
            .ratio(if s.saving { 1.0 } else { ratio.unwrap_or(0.0) })
            .label(label.bold())
            .gauge_style(Style::new().fg(ACCENT).bg(SELECTED)),
        Rect { height: 1, ..gauge },
    );
    let of = estimate.map_or(String::new(), |n| format!(" of {}", thousands(n)));
    f.render_widget(
        Paragraph::new(Line::from(vec![
            format!("{}{of}", thousands(s.checked)).bold(),
            " files checked · ".fg(DIM),
            thousands(s.changed).bold(),
            " new or changed · ".fg(DIM),
            thousands(s.chunks).bold(),
            " passages".fg(DIM),
        ])),
        counts,
    );
    let left = ratio
        .filter(|&r| r > 0.02 && !s.saving)
        .map(|r| elapsed.mul_f64((1.0 - r) / r));
    let mut timing_line = vec!["Elapsed ".fg(DIM), clock(elapsed).bold()];
    if let Some(left) = left {
        timing_line.extend(["  ·  about ".fg(DIM), clock(left).bold(), " left".fg(DIM)]);
    }
    f.render_widget(Paragraph::new(Line::from(timing_line)), timing);
    let path = if s.saving {
        "Writing the index…".to_owned()
    } else if s.path.as_os_str().is_empty() {
        "Starting…".to_owned()
    } else {
        elide_front(
            &tilde(&s.path, Some(home)),
            usize::from(current.width.saturating_sub(2)),
        )
    };
    f.render_widget(Paragraph::new(path.fg(DIM)), current);
    f.render_widget(
        Paragraph::new(" ^C stop (files indexed so far stay searchable; `rove index` continues)")
            .fg(DIM),
        footer,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(app: &mut App, code: KeyCode) -> Outcome {
        app.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn plan_adds_ticked_new_folders_and_removes_unticked_indexed_ones() {
        let home = tempfile::tempdir().unwrap();
        for d in ["Documents", "Desktop", "Code/rove", "Old"] {
            fs::create_dir_all(home.path().join(d)).unwrap();
        }
        let old = home.path().join("Old");
        let mut app = App::new(home.path(), std::slice::from_ref(&old));
        assert!(!app.first_run);
        // Suggestions start unticked once something is indexed.
        assert_eq!(app.plan().add, Vec::<PathBuf>::new());

        press(&mut app, KeyCode::Char(' ')); // untick Old
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char(' ')); // tick Documents
        press(&mut app, KeyCode::Tab);
        for c in "cod".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        press(&mut app, KeyCode::Right); // open Code
        press(&mut app, KeyCode::Enter); // add Code/rove
        assert!(matches!(press(&mut app, KeyCode::Enter), Outcome::Done));

        let plan = app.plan();
        assert_eq!(
            plan.add,
            [home.path().join("Documents"), home.path().join("Code/rove")]
        );
        assert_eq!(plan.remove, [old]);
    }

    #[test]
    fn first_run_ticks_suggestions_and_requires_a_folder() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join("Documents")).unwrap();
        let mut app = App::new(home.path(), &[]);
        assert_eq!(app.plan().add, [home.path().join("Documents")]);
        press(&mut app, KeyCode::Char(' '));
        assert!(matches!(press(&mut app, KeyCode::Enter), Outcome::Continue));
        assert!(app.note.is_some());
    }

    #[test]
    fn thousands_separators() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(1234567), "1,234,567");
    }
}
