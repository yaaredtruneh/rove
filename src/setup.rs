//! Full-screen folder setup and indexing progress.
//!
//! The folder screen is one tree of the home folder. A ticked folder is searched with
//! everything inside it; unticking a folder inside a ticked one excludes it.

use crate::{
    ingest::Status,
    tui::{ACCENT, DIM, MARK, elide_front, tilde},
    walk::{self, IgnoreFiles, Rules, Skip},
};
use anyhow::Result;
use ratatui::{
    Frame,
    crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    layout::{Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Gauge, List, ListItem, ListState, Padding, Paragraph, Wrap},
};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

const SUGGESTED: &[&str] = &["Documents", "Desktop", "Downloads"];
const REMOVE: Color = Color::Rgb(247, 118, 142);
const SELECTED: Color = Color::Rgb(40, 44, 62);
const COUNT_BUDGET: Duration = Duration::from_secs(3);

/// The folders the user chose, and how that differs from what is indexed.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub roots: Vec<PathBuf>,
    pub excludes: Vec<PathBuf>,
    /// Roots that are not indexed yet.
    pub add: Vec<PathBuf>,
    /// Indexed roots the user no longer wants searched.
    pub remove: Vec<PathBuf>,
    /// Files to walk, when every count finished.
    pub estimate: Option<usize>,
    /// Whether anything differs from the current index.
    pub changed: bool,
}

/// Ticked roots and excluded folders. The nearest ticked, excluded or skipped-by-default
/// ancestor (or the folder itself) decides whether a folder is searched.
#[derive(Clone, Debug, Default, PartialEq)]
struct Selection {
    roots: BTreeSet<PathBuf>,
    excludes: BTreeSet<PathBuf>,
    /// Skipped by default (build folders, bundles, `.roveignore`); ticking one makes it
    /// a root of its own.
    blocked: BTreeSet<PathBuf>,
}

impl Selection {
    fn nearest(&self, path: &Path) -> Option<bool> {
        path.ancestors().find_map(|a| {
            if self.roots.contains(a) {
                Some(true)
            } else if self.excludes.contains(a) || self.blocked.contains(a) {
                Some(false)
            } else {
                None
            }
        })
    }

    fn included(&self, path: &Path) -> bool {
        self.nearest(path) == Some(true)
    }

    /// Searched, but with something excluded inside (or the reverse).
    fn partial(&self, path: &Path) -> bool {
        let inside = |set: &BTreeSet<PathBuf>| set.iter().any(|p| p != path && p.starts_with(path));
        if self.included(path) {
            inside(&self.excludes)
        } else {
            inside(&self.roots)
        }
    }

    /// Flips `path`; choices made inside it are superseded.
    fn toggle(&mut self, path: &Path) {
        if self.included(path) {
            if !self.roots.remove(path) {
                self.excludes.insert(path.to_owned());
            }
        } else if !self.excludes.remove(path) {
            self.roots.insert(path.to_owned());
        }
        self.roots.retain(|p| p == path || !p.starts_with(path));
        self.excludes.retain(|p| p == path || !p.starts_with(path));
        self.normalize();
    }

    /// Drops choices that repeat what their parent already decides.
    fn normalize(&mut self) {
        let parent = |s: &Self, p: &Path| p.parent().and_then(|q| s.nearest(q));
        for x in self.excludes.clone() {
            if parent(self, &x) != Some(true) {
                self.excludes.remove(&x);
            }
        }
        for r in self.roots.clone() {
            if parent(self, &r) == Some(true) && !self.blocked.contains(&r) {
                self.roots.remove(&r);
            }
        }
    }
}

/// Lists the subfolders worth showing, sorted case-insensitively.
fn subfolders(dir: &Path, rules: &Rules) -> Vec<PathBuf> {
    let mut children: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| !walk::hidden(&e.file_name()) && !rules.excludes(&e.path()))
        .map(|e| e.path())
        .collect();
    children.sort_by_key(|p| name(p).to_lowercase());
    children
}

/// Counts files the indexer would visit, giving up after `budget`.
/// Returns (count, complete).
fn count_files(root: &Path, rules: &Rules, budget: Duration) -> (usize, bool) {
    let start = Instant::now();
    let mut count = 0;
    for item in walk::walk(root, rules) {
        if matches!(item, walk::Item::File(_)) {
            count += 1;
            if count % 256 == 0 && start.elapsed() > budget {
                return (count, false);
            }
        }
    }
    (count, true)
}

/// Two background threads counting files for folders as they come into view.
struct Counter {
    queue: mpsc::Sender<PathBuf>,
    results: mpsc::Receiver<(PathBuf, usize, bool)>,
    requested: HashSet<PathBuf>,
    counts: HashMap<PathBuf, (usize, bool)>,
}

impl Counter {
    fn new(rules: Rules) -> Self {
        let (queue, jobs) = mpsc::channel::<PathBuf>();
        let (done, results) = mpsc::channel();
        let jobs = Arc::new(Mutex::new(jobs));
        for _ in 0..2 {
            let (jobs, done, rules) = (jobs.clone(), done.clone(), rules.clone());
            thread::spawn(move || {
                loop {
                    let Ok(path) = jobs
                        .lock()
                        .map_err(drop)
                        .and_then(|j| j.recv().map_err(drop))
                    else {
                        return;
                    };
                    let (n, complete) = count_files(&path, &rules, COUNT_BUDGET);
                    if done.send((path, n, complete)).is_err() {
                        return;
                    }
                }
            });
        }
        Self {
            queue,
            results,
            requested: HashSet::new(),
            counts: HashMap::new(),
        }
    }
    fn request(&mut self, path: &Path) {
        if self.requested.insert(path.to_owned()) {
            let _ = self.queue.send(path.to_owned());
        }
    }
    fn receive(&mut self) {
        while let Ok((path, n, complete)) = self.results.try_recv() {
            self.counts.insert(path, (n, complete));
        }
    }
}

struct App {
    home: PathBuf,
    rules: Rules,
    indexed: Selection,
    selection: Selection,
    top: Vec<PathBuf>,
    children: HashMap<PathBuf, Vec<PathBuf>>,
    ignores: IgnoreFiles,
    skips: HashMap<PathBuf, Skip>,
    expanded: HashSet<PathBuf>,
    list: ListState,
    counter: Counter,
    note: Option<String>,
}

enum Outcome {
    Continue,
    Done,
    Cancel,
}

impl App {
    fn new(home: &Path, rules: Rules, roots: &[PathBuf], excludes: &[PathBuf]) -> Self {
        let indexed = Selection {
            roots: roots.iter().cloned().collect(),
            excludes: excludes.iter().cloned().collect(),
            blocked: BTreeSet::new(),
        };
        let mut selection = indexed.clone();
        if roots.is_empty() {
            selection.roots = SUGGESTED
                .iter()
                .map(|n| home.join(n))
                .filter(|p| p.is_dir())
                .collect();
        }
        // Chosen folders outside the home folder get their own top-level rows.
        let mut top = vec![home.to_owned()];
        top.extend(roots.iter().filter(|r| !r.starts_with(home)).cloned());
        let mut expanded: HashSet<PathBuf> = [home.to_owned()].into();
        for p in selection.roots.iter().chain(&selection.excludes) {
            expanded.extend(
                p.ancestors()
                    .skip(1)
                    .filter(|a| a.starts_with(home))
                    .map(Path::to_owned),
            );
        }
        let mut list = ListState::default();
        list.select(Some(0));
        let mut app = Self {
            home: home.to_owned(),
            counter: Counter::new(rules.clone()),
            rules,
            indexed,
            selection,
            top,
            children: HashMap::new(),
            ignores: IgnoreFiles::default(),
            skips: HashMap::new(),
            expanded,
            list,
            note: None,
        };
        // Known before any toggle, so a skipped folder the user ticked stays a root.
        for root in roots {
            app.note_skip(root);
        }
        app
    }

    fn children(&mut self, dir: &Path) -> &[PathBuf] {
        if !self.children.contains_key(dir) {
            let list = subfolders(dir, &self.rules);
            for child in &list {
                self.note_skip(child);
            }
            self.children.insert(dir.to_owned(), list);
        }
        &self.children[dir]
    }

    fn note_skip(&mut self, dir: &Path) {
        if let Some(skip) = self.ignores.skip(dir) {
            self.skips.insert(dir.to_owned(), skip);
            self.selection.blocked.insert(dir.to_owned());
        }
    }

    /// Visible rows as (folder, depth), depth-first.
    fn rows(&mut self) -> Vec<(PathBuf, usize)> {
        let mut rows = Vec::new();
        let mut stack: Vec<(PathBuf, usize)> =
            self.top.iter().rev().map(|p| (p.clone(), 0)).collect();
        while let Some((path, depth)) = stack.pop() {
            if self.expanded.contains(&path) {
                let children = self.children(&path).to_vec();
                stack.extend(children.into_iter().rev().map(|c| (c, depth + 1)));
            }
            rows.push((path, depth));
        }
        rows
    }

    fn plan(&self) -> Plan {
        let roots: Vec<PathBuf> = self.selection.roots.iter().cloned().collect();
        let add: Vec<PathBuf> = roots
            .iter()
            .filter(|r| !self.indexed.roots.contains(*r))
            .cloned()
            .collect();
        let complete = |p: &PathBuf| self.counter.counts.get(p).filter(|c| c.1).map(|c| c.0);
        let excluded: Option<usize> = self.selection.excludes.iter().map(complete).sum();
        let estimate = roots
            .iter()
            .map(complete)
            .sum::<Option<usize>>()
            .zip(excluded)
            .map(|(n, x)| n.saturating_sub(x));
        Plan {
            remove: self
                .indexed
                .roots
                .iter()
                .filter(|r| !self.selection.roots.contains(*r))
                .cloned()
                .collect(),
            excludes: self.selection.excludes.iter().cloned().collect(),
            changed: self.selection.roots != self.indexed.roots
                || self.selection.excludes != self.indexed.excludes,
            roots,
            add,
            estimate,
        }
    }

    fn key(&mut self, key: KeyEvent) -> Outcome {
        self.note = None;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if (ctrl && key.code == KeyCode::Char('c')) || key.code == KeyCode::Esc {
            return Outcome::Cancel;
        }
        let rows = self.rows();
        let Some(i) = self.list.selected() else {
            return Outcome::Continue;
        };
        let (path, depth) = rows[i].clone();
        match key.code {
            KeyCode::Up => self.list.select(Some(i.saturating_sub(1))),
            KeyCode::Down => self.list.select(Some((i + 1).min(rows.len() - 1))),
            KeyCode::PageUp => self.list.select(Some(i.saturating_sub(15))),
            KeyCode::PageDown => self.list.select(Some((i + 15).min(rows.len() - 1))),
            KeyCode::Right => {
                if self.expanded.contains(&path) {
                    if rows.get(i + 1).is_some_and(|r| r.1 > depth) {
                        self.list.select(Some(i + 1));
                    }
                } else if self.children(&path).is_empty() {
                    self.note = Some(format!("{} has no subfolders", name(&path)));
                } else {
                    self.expanded.insert(path);
                }
            }
            KeyCode::Left => {
                if self.expanded.remove(&path) {
                } else if let Some(parent) = rows[..i].iter().rposition(|r| r.1 < depth) {
                    self.list.select(Some(parent));
                }
            }
            KeyCode::Char(' ') => self.selection.toggle(&path),
            KeyCode::Enter => {
                if self.selection.roots.is_empty() {
                    self.note = Some("Tick at least one folder to search.".into());
                } else {
                    return Outcome::Done;
                }
            }
            _ => {}
        }
        Outcome::Continue
    }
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

fn count_label(count: Option<&(usize, bool)>) -> String {
    match count {
        None => "…".to_owned(),
        Some((n, true)) => format!("{} files", thousands(*n)),
        Some((n, false)) => format!("{}+ files", thousands(*n)),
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

fn panel(title: &str) -> Block<'_> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACCENT))
        .title(Span::styled(
            format!(" {title} "),
            Style::new().fg(ACCENT).bold(),
        ))
}

fn draw(f: &mut Frame, app: &mut App) {
    let [top, body, summary, footer] = Layout::vertical([
        Constraint::Length(5),
        Constraint::Min(6),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(f.area());
    header(
        f,
        top,
        "Folders",
        vec![
            Line::from(
                "Tick the folders Rove should search. Untick a folder inside a ticked one to leave it out (✗).",
            ),
            Line::from(
                "Grey ✗: skipped by default (build folders, app bundles, .roveignore). Tick to search anyway."
                    .fg(DIM),
            ),
            Line::from("Hidden files and ~/Library are never searched. Nothing leaves this Mac.".fg(DIM)),
        ],
    );
    draw_tree(f, app, body);

    let plan = app.plan();
    let counts = &app.counter.counts;
    let total: usize = plan
        .roots
        .iter()
        .filter_map(|r| counts.get(r))
        .map(|c| c.0)
        .sum();
    let excluded: usize = plan
        .excludes
        .iter()
        .filter_map(|x| counts.get(x))
        .map(|c| c.0)
        .sum();
    let mut parts = vec![Span::raw(format!(
        " {} folder{} · about {} files",
        plan.roots.len(),
        if plan.roots.len() == 1 { "" } else { "s" },
        thousands(total.saturating_sub(excluded))
    ))];
    if !plan.excludes.is_empty() {
        parts.push(format!(" · {} left out", plan.excludes.len()).fg(DIM));
    }
    if !plan.add.is_empty() {
        parts.push(format!(" · {} new", plan.add.len()).fg(ACCENT));
    }
    if !plan.remove.is_empty() {
        parts.push(format!(" · {} to remove", plan.remove.len()).fg(REMOVE));
    }
    if let Some(note) = &app.note {
        parts = vec![format!(" {note}").fg(MARK)];
    }
    f.render_widget(Paragraph::new(Line::from(parts)), summary);
    f.render_widget(
        Paragraph::new(
            " ↑↓ move   → open   ← close   space tick/untick   ⏎ start indexing   esc cancel",
        )
        .fg(DIM),
        footer,
    );
}

fn draw_tree(f: &mut Frame, app: &mut App, area: Rect) {
    let rows = app.rows();
    let inner_width = usize::from(area.width.saturating_sub(3));
    let offset = app.list.offset();
    let visible = usize::from(area.height.saturating_sub(2));
    for (path, _) in rows.iter().skip(offset).take(visible + 1) {
        app.counter.request(path);
    }
    app.counter.receive();
    let items: Vec<ListItem> = rows
        .iter()
        .map(|(path, depth)| {
            let s = &app.selection;
            let skip = app.skips.get(path).filter(|_| !s.included(path));
            let (mark, mark_style) = if s.partial(path) {
                ("–", Style::new().fg(ACCENT))
            } else if s.included(path) {
                ("✓", Style::new().fg(ACCENT).bold())
            } else if s.excludes.contains(path) {
                ("✗", Style::new().fg(MARK).bold())
            } else if skip.is_some() {
                ("✗", Style::new().fg(DIM))
            } else {
                (" ", Style::new())
            };
            let arrow = if app.expanded.contains(path) {
                "▾ "
            } else if app.children.get(path).is_some_and(Vec::is_empty) {
                "  "
            } else {
                "▸ "
            };
            let label = if *depth == 0 {
                tilde(path, Some(&app.home))
            } else {
                name(path)
            };
            let state = match (
                s.roots.contains(path),
                s.excludes.contains(path),
                app.indexed.roots.contains(path),
                s.included(path),
            ) {
                (true, _, true, _) => "indexed".fg(DIM),
                (true, _, false, _) => "new".fg(ACCENT).bold(),
                (_, true, _, _) => "left out".fg(MARK),
                (false, _, true, false) => "remove".fg(REMOVE).bold(),
                _ => skip.map_or("".into(), |k| k.reason().fg(DIM)),
            };
            let count = count_label(app.counter.counts.get(path));
            let indent = "  ".repeat(*depth);
            let fixed = indent.chars().count() + 2 + 4 + 14 + 2 + 12;
            let width = inner_width.saturating_sub(fixed).max(8);
            let label = elide_front(&label, width);
            let name_style = if s.included(path) {
                Style::new().bold()
            } else {
                Style::new().fg(DIM)
            };
            ListItem::new(Line::from(vec![
                Span::raw(indent),
                arrow.fg(DIM),
                Span::raw("["),
                Span::styled(mark, mark_style),
                Span::raw("] "),
                Span::styled(format!("{label:<width$}"), name_style),
                format!("{count:>14}").fg(DIM),
                Span::raw("  "),
                state,
            ]))
        })
        .collect();
    let list = List::new(items)
        .block(panel("Your folders"))
        .highlight_style(Style::new().bg(SELECTED))
        .highlight_symbol("▌");
    f.render_stateful_widget(list, area, &mut app.list);
}

/// Shows the folder screen. Returns None if the user cancels.
pub fn choose(
    home: &Path,
    rules: Rules,
    roots: &[PathBuf],
    excludes: &[PathBuf],
) -> Result<Option<Plan>> {
    let mut app = App::new(home, rules, roots, excludes);
    let mut terminal = ratatui::init();
    let outcome = (|| -> Result<Option<Plan>> {
        loop {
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
    let block = panel("Progress").padding(Padding::new(1, 1, 1, 0));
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

    fn select(app: &mut App, path: &Path) {
        let i = app.rows().iter().position(|r| r.0 == path).unwrap();
        app.list.select(Some(i));
    }

    fn selected(app: &mut App) -> PathBuf {
        let i = app.list.selected().unwrap();
        app.rows().swap_remove(i).0
    }

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn unticking_inside_a_ticked_folder_excludes_it_and_ticking_again_restores_it() {
        let mut s = Selection::default();
        s.toggle(&p("/h/Home"));
        s.toggle(&p("/h/Home/Rove"));
        assert!(s.included(&p("/h/Home/Notes/a")));
        assert!(!s.included(&p("/h/Home/Rove/src")));
        assert!(s.partial(&p("/h/Home")));
        assert_eq!(s.excludes, [p("/h/Home/Rove")].into());

        s.toggle(&p("/h/Home/Rove"));
        assert!(s.included(&p("/h/Home/Rove/src")));
        assert!(s.excludes.is_empty());
    }

    #[test]
    fn ticking_a_parent_supersedes_choices_inside_it() {
        let mut s = Selection::default();
        s.toggle(&p("/h/Home/A"));
        s.toggle(&p("/h/Home/B"));
        s.toggle(&p("/h/Home"));
        assert_eq!(s.roots, [p("/h/Home")].into());
        // Unticking the root drops its exclusions with it.
        s.toggle(&p("/h/Home/A"));
        s.toggle(&p("/h/Home"));
        assert_eq!(s, Selection::default());
    }

    #[test]
    fn a_folder_inside_an_excluded_one_can_be_ticked() {
        let mut s = Selection::default();
        s.toggle(&p("/h/Home"));
        s.toggle(&p("/h/Home/Rove"));
        s.toggle(&p("/h/Home/Rove/docs"));
        assert!(s.included(&p("/h/Home/Rove/docs/x")));
        assert!(!s.included(&p("/h/Home/Rove/src")));
    }

    #[test]
    fn plan_reflects_the_tree() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        for d in ["Documents", "Home/Rove/src", "Home/Notes", "Old"] {
            fs::create_dir_all(home.join(d)).unwrap();
        }
        let old = home.join("Old");
        let mut app = App::new(&home, Rules::default(), std::slice::from_ref(&old), &[]);
        assert!(!app.plan().changed);

        select(&mut app, &old);
        press(&mut app, KeyCode::Char(' '));
        select(&mut app, &home.join("Home"));
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Right);
        select(&mut app, &home.join("Home/Rove"));
        press(&mut app, KeyCode::Char(' '));
        assert!(matches!(press(&mut app, KeyCode::Enter), Outcome::Done));

        let plan = app.plan();
        assert!(plan.changed);
        assert_eq!(plan.roots, [home.join("Home")]);
        assert_eq!(plan.add, [home.join("Home")]);
        assert_eq!(plan.remove, [old]);
        assert_eq!(plan.excludes, [home.join("Home/Rove")]);
    }

    #[test]
    fn skipped_folders_show_as_left_out_and_ticking_one_searches_it() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        for d in ["Code/app/node_modules", "Code/app/data", "Code/app/src"] {
            fs::create_dir_all(home.join(d)).unwrap();
        }
        fs::write(home.join("Code/app/.roveignore"), "data/\n").unwrap();
        let mut app = App::new(&home, Rules::default(), &[home.join("Code")], &[]);
        app.expanded
            .extend([home.join("Code"), home.join("Code/app")]);
        app.rows();
        let (modules, data) = (
            home.join("Code/app/node_modules"),
            home.join("Code/app/data"),
        );
        assert_eq!(app.skips.get(&modules), Some(&Skip::Build));
        assert_eq!(app.skips.get(&data), Some(&Skip::Ignored));
        assert!(!app.selection.included(&modules));
        assert!(app.selection.included(&home.join("Code/app/src")));

        select(&mut app, &modules);
        press(&mut app, KeyCode::Char(' '));
        select(&mut app, &home.join("Code/app/src"));
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(app.plan().roots, [home.join("Code"), modules.clone()]);
        assert_eq!(app.plan().excludes, [home.join("Code/app/src")]);

        let mut reopened = App::new(&home, Rules::default(), &app.plan().roots, &[]);
        reopened
            .expanded
            .extend([home.join("Code"), home.join("Code/app")]);
        select(&mut reopened, &data);
        press(&mut reopened, KeyCode::Char(' '));
        assert_eq!(reopened.plan().roots, [home.join("Code"), data, modules]);
    }

    #[test]
    fn the_tree_marks_left_out_and_skipped_folders() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        for d in ["Code/node_modules", "Code/Private", "Code/src"] {
            fs::create_dir_all(home.join(d)).unwrap();
        }
        let mut app = App::new(
            &home,
            Rules::default(),
            &[home.join("Code")],
            &[home.join("Code/Private")],
        );
        app.expanded.insert(home.join("Code"));
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(110, 16)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let screen: Vec<String> = terminal
            .backend()
            .buffer()
            .content
            .chunks(110)
            .map(|row| row.iter().map(|c| c.symbol()).collect())
            .collect();
        if std::env::var_os("ROVE_SHOW").is_some() {
            println!("{}", screen.join("\n"));
        }
        let row = |name: &str| screen.iter().find(|l| l.contains(name)).unwrap().clone();
        assert!(
            row("node_modules").contains("[✗]") && row("node_modules").contains("build folder")
        );
        assert!(row("Private").contains("[✗]") && row("Private").contains("left out"));
        assert!(row("src").contains("[✓]"));
        assert!(row("Code").contains("[–]"));
    }

    #[test]
    fn first_run_ticks_the_usual_folders_and_requires_one() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join("Documents")).unwrap();
        let mut app = App::new(home.path(), Rules::default(), &[], &[]);
        assert_eq!(app.plan().add, [home.path().join("Documents")]);
        select(&mut app, &home.path().join("Documents"));
        press(&mut app, KeyCode::Char(' '));
        assert!(matches!(press(&mut app, KeyCode::Enter), Outcome::Continue));
        assert!(app.note.is_some());
    }

    #[test]
    fn arrows_open_and_close_folders() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join("A/B")).unwrap();
        let mut app = App::new(home.path(), Rules::default(), &[], &[]);
        select(&mut app, &home.path().join("A"));
        press(&mut app, KeyCode::Right);
        assert!(app.rows().iter().any(|r| r.0 == home.path().join("A/B")));
        press(&mut app, KeyCode::Right);
        assert_eq!(selected(&mut app), home.path().join("A/B"));
        press(&mut app, KeyCode::Left);
        assert_eq!(selected(&mut app), home.path().join("A"));
        press(&mut app, KeyCode::Left);
        assert!(!app.rows().iter().any(|r| r.0 == home.path().join("A/B")));
    }

    #[test]
    fn thousands_separators() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(1234567), "1,234,567");
    }
}
