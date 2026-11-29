//! The folder screen: one tree of the home folder where the user ticks what to search.
//!
//! A ticked folder is searched with everything inside it; unticking a folder inside a
//! ticked one leaves it out. Folders skipped by default (build folders, bundles,
//! `.roveignore` matches) show a grey ✗ and can be ticked to search them anyway.
//! The result is a [`Plan`]; [`crate::commands::setup`] carries it out.

mod count;
mod selection;

use crate::{
    ui::{ACCENT, DIM, MARK, SELECTED, elide_front, file_name, header, panel, thousands, tilde},
    walk::{self, IgnoreFiles, Rules, Skip},
};
use anyhow::Result;
use count::Counter;
use ratatui::{
    Frame,
    crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    layout::{Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph},
};
use selection::Selection;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

/// Ticked on first run when they exist.
const SUGGESTED: &[&str] = &["Documents", "Desktop", "Downloads"];
const REMOVE: Color = Color::Rgb(247, 118, 142);
const PAGE: usize = 15;
/// Columns taken by everything in a row except the folder name.
const ROW_FIXED: usize = 2 + 4 + 14 + 2 + 12;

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

/// Lists the subfolders worth showing, sorted case-insensitively. Hidden folders and
/// ones that are never indexed are left out of the tree entirely.
fn subfolders(dir: &Path, rules: &Rules) -> Vec<PathBuf> {
    let mut children: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| !walk::hidden(&e.file_name()) && !rules.excludes(&e.path()))
        .map(|e| e.path())
        .collect();
    children.sort_by_key(|p| file_name(p).to_lowercase());
    children
}

enum Outcome {
    Continue,
    Done,
    Cancel,
}

struct App {
    home: PathBuf,
    rules: Rules,
    /// What the index holds now, to show what will change.
    indexed: Selection,
    selection: Selection,
    /// Top-level rows: home, plus chosen folders outside it.
    top: Vec<PathBuf>,
    /// Subfolders of each folder listed so far.
    children: HashMap<PathBuf, Vec<PathBuf>>,
    ignores: IgnoreFiles,
    skips: HashMap<PathBuf, Skip>,
    expanded: HashSet<PathBuf>,
    list: ListState,
    counter: Counter,
    /// A one-off message replacing the summary line until the next key.
    note: Option<String>,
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
        let mut top = vec![home.to_owned()];
        top.extend(roots.iter().filter(|r| !r.starts_with(home)).cloned());
        // Open the tree down to every choice, so nothing chosen is hidden.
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
            counter: Counter::new(&rules),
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
        let s = &self.selection;
        let roots: Vec<PathBuf> = s.roots.iter().cloned().collect();
        let complete = |p: &PathBuf| self.counter.complete(p);
        let excluded: Option<usize> = s.excludes.iter().map(complete).sum();
        let estimate = roots
            .iter()
            .map(complete)
            .sum::<Option<usize>>()
            .zip(excluded)
            .map(|(n, x)| n.saturating_sub(x));
        Plan {
            add: roots
                .iter()
                .filter(|r| !self.indexed.roots.contains(*r))
                .cloned()
                .collect(),
            remove: self
                .indexed
                .roots
                .iter()
                .filter(|r| !s.roots.contains(*r))
                .cloned()
                .collect(),
            excludes: s.excludes.iter().cloned().collect(),
            changed: s.roots != self.indexed.roots || s.excludes != self.indexed.excludes,
            roots,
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
        let last = rows.len() - 1;
        match key.code {
            KeyCode::Up => self.list.select(Some(i.saturating_sub(1))),
            KeyCode::Down => self.list.select(Some((i + 1).min(last))),
            KeyCode::PageUp => self.list.select(Some(i.saturating_sub(PAGE))),
            KeyCode::PageDown => self.list.select(Some((i + PAGE).min(last))),
            KeyCode::Right => self.open(&rows, i),
            KeyCode::Left => self.close(&rows, i),
            KeyCode::Char(' ') => self.selection.toggle(&rows[i].0),
            KeyCode::Enter if self.selection.roots.is_empty() => {
                self.note = Some("Tick at least one folder to search.".into());
            }
            KeyCode::Enter => return Outcome::Done,
            _ => {}
        }
        Outcome::Continue
    }

    /// → : expands the folder, or moves into it if already expanded.
    fn open(&mut self, rows: &[(PathBuf, usize)], i: usize) {
        let (path, depth) = &rows[i];
        if self.expanded.contains(path) {
            if rows.get(i + 1).is_some_and(|r| r.1 > *depth) {
                self.list.select(Some(i + 1));
            }
        } else if self.children(path).is_empty() {
            self.note = Some(format!("{} has no subfolders", file_name(path)));
        } else {
            self.expanded.insert(path.clone());
        }
    }

    /// ← : collapses the folder, or moves to its parent if already collapsed.
    fn close(&mut self, rows: &[(PathBuf, usize)], i: usize) {
        let (path, depth) = &rows[i];
        if !self.expanded.remove(path)
            && let Some(parent) = rows[..i].iter().rposition(|r| r.1 < *depth)
        {
            self.list.select(Some(parent));
        }
    }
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
                "Tick the folders Rove should search. \
                 Untick a folder inside a ticked one to leave it out (✗).",
            ),
            Line::from(
                "Grey ✗: skipped by default (build folders, app bundles, .roveignore). \
                 Tick to search anyway."
                    .fg(DIM),
            ),
            Line::from(
                "Hidden files and ~/Library are never searched. Nothing leaves this computer."
                    .fg(DIM),
            ),
        ],
    );
    draw_tree(f, app, body);
    f.render_widget(Paragraph::new(summary_line(app)), summary);
    let keys = " ↑↓ move   → open   ← close   space tick/untick   ⏎ start indexing   esc cancel";
    f.render_widget(Paragraph::new(keys).fg(DIM), footer);
}

/// "3 folders · about 12,345 files · 1 left out · 2 new", or the current note.
fn summary_line(app: &App) -> Line<'static> {
    if let Some(note) = &app.note {
        return Line::from(format!(" {note}").fg(MARK));
    }
    let plan = app.plan();
    let counted = |paths: &[PathBuf]| -> usize {
        paths
            .iter()
            .filter_map(|p| app.counter.counts.get(p))
            .map(|c| c.0)
            .sum()
    };
    let files = counted(&plan.roots).saturating_sub(counted(&plan.excludes));
    let plural = if plan.roots.len() == 1 { "" } else { "s" };
    let mut parts = vec![Span::raw(format!(
        " {} folder{plural} · about {} files",
        plan.roots.len(),
        thousands(files)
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
    Line::from(parts)
}

fn draw_tree(f: &mut Frame, app: &mut App, area: Rect) {
    let rows = app.rows();
    let visible = usize::from(area.height.saturating_sub(2));
    for (path, _) in rows.iter().skip(app.list.offset()).take(visible + 1) {
        app.counter.request(path);
    }
    app.counter.receive();
    let width = usize::from(area.width.saturating_sub(3));
    let items: Vec<ListItem> = rows
        .iter()
        .map(|(path, depth)| row(app, path, *depth, width))
        .collect();
    let list = List::new(items)
        .block(panel("Your folders"))
        .highlight_style(Style::new().bg(SELECTED))
        .highlight_symbol("▌");
    f.render_stateful_widget(list, area, &mut app.list);
}

/// One folder: arrow, checkbox, name, file count, and what will happen to it.
fn row(app: &App, path: &Path, depth: usize, width: usize) -> ListItem<'static> {
    let s = &app.selection;
    let included = s.included(path);
    let skip = app.skips.get(path).filter(|_| !included);
    let (mark, mark_style) = if s.partial(path) {
        ("–", Style::new().fg(ACCENT))
    } else if included {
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
    let state = match (
        s.roots.contains(path),
        s.excludes.contains(path),
        app.indexed.roots.contains(path),
    ) {
        (true, _, true) => "indexed".fg(DIM),
        (true, _, false) => "new".fg(ACCENT).bold(),
        (_, true, _) => "left out".fg(MARK),
        (false, _, true) if !included => "remove".fg(REMOVE).bold(),
        _ => skip.map_or("".into(), |k| k.reason().fg(DIM)),
    };
    let label = if depth == 0 {
        tilde(path, Some(&app.home))
    } else {
        file_name(path)
    };
    let indent = "  ".repeat(depth);
    let width = width.saturating_sub(indent.len() + ROW_FIXED).max(8);
    let label = elide_front(&label, width);
    let name_style = if included {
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
        format!("{:>14}", app.counter.label(path)).fg(DIM),
        Span::raw("  "),
        state,
    ]))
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

    fn home_with(dirs: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        for d in dirs {
            fs::create_dir_all(home.join(d)).unwrap();
        }
        (dir, home)
    }

    fn render(app: &mut App, width: u16, height: u16) -> Vec<String> {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, app)).unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .chunks(usize::from(width))
            .map(|row| row.iter().map(ratatui::buffer::Cell::symbol).collect())
            .collect()
    }

    #[test]
    fn the_folder_screen_says_nothing_leaves_this_computer() {
        let (_dir, home) = home_with(&["Documents"]);
        let mut app = App::new(&home, Rules::default(), &[], &[]);
        let screen = render(&mut app, 120, 30);
        assert!(
            screen
                .iter()
                .any(|line| line.contains("Nothing leaves this computer."))
        );
    }

    #[test]
    fn plan_reflects_the_tree() {
        let (_dir, home) = home_with(&["Documents", "Home/Rove/src", "Home/Notes", "Old"]);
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
        let (_dir, home) = home_with(&["Code/app/node_modules", "Code/app/data", "Code/app/src"]);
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
        let (_dir, home) = home_with(&["Code/node_modules", "Code/Private", "Code/src"]);
        let excluded = [home.join("Code/Private")];
        let mut app = App::new(&home, Rules::default(), &[home.join("Code")], &excluded);
        app.expanded.insert(home.join("Code"));
        let screen = render(&mut app, 110, 16);
        if std::env::var_os("ROVE_SHOW").is_some() {
            #[allow(clippy::print_stdout, reason = "ROVE_SHOW asks to see the screen")]
            {
                println!("{}", screen.join("\n"));
            }
        }
        let row = |name: &str| screen.iter().find(|l| l.contains(name)).unwrap().clone();
        assert!(
            row("node_modules").contains("[✗]") && row("node_modules").contains("build folder")
        );
        assert!(row("Private").contains("[✗]") && row("Private").contains("left out"));
        assert!(row("src").contains("[✓]"));
        assert!(row("Code").contains("[–]") && row("Code").contains("indexed"));
        assert!(screen.iter().any(|l| l.contains("1 folder · about")));
    }

    #[test]
    fn first_run_ticks_the_usual_folders_and_requires_one() {
        let (_dir, home) = home_with(&["Documents"]);
        let mut app = App::new(&home, Rules::default(), &[], &[]);
        assert_eq!(app.plan().add, [home.join("Documents")]);
        select(&mut app, &home.join("Documents"));
        press(&mut app, KeyCode::Char(' '));
        assert!(matches!(press(&mut app, KeyCode::Enter), Outcome::Continue));
        assert!(app.note.is_some());
    }

    #[test]
    fn arrows_open_and_close_folders() {
        let (_dir, home) = home_with(&["A/B"]);
        let mut app = App::new(&home, Rules::default(), &[], &[]);
        select(&mut app, &home.join("A"));
        press(&mut app, KeyCode::Right);
        assert!(app.rows().iter().any(|r| r.0 == home.join("A/B")));
        press(&mut app, KeyCode::Right);
        assert_eq!(selected(&mut app), home.join("A/B"));
        press(&mut app, KeyCode::Right);
        assert!(
            app.note
                .as_deref()
                .is_some_and(|n| n.contains("no subfolders"))
        );
        press(&mut app, KeyCode::Left);
        assert_eq!(selected(&mut app), home.join("A"));
        press(&mut app, KeyCode::Left);
        assert!(!app.rows().iter().any(|r| r.0 == home.join("A/B")));
        assert!(matches!(press(&mut app, KeyCode::Esc), Outcome::Cancel));
    }
}
