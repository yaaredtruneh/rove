//! The search screen's state, and what each key and wheel notch does to it.

use super::{Exit, Job, history::History};
use crate::{
    live::{Item, Live},
    platform,
    preview::Document,
    search::{Hit, Mode, Request, Response, is_stopword},
    ui::file_name,
};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind},
    layout::Rect,
    widgets::ListState,
};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

/// Rows per wheel notch or ⌥↑/⌥↓.
const SCROLL_STEP: isize = 3;
/// How soon to ask again while the model is still loading.
const RETRY: Duration = Duration::from_millis(100);

/// What the screen should do after a key.
#[derive(Debug, PartialEq)]
pub(super) enum Step {
    Stay,
    Exit(Exit),
    Open,
    Reveal,
}

pub(super) struct App {
    pub(super) query: String,
    pub(super) history: History,
    /// Index into history while walking it with the arrow keys.
    pub(super) browsing: Option<usize>,
    pub(super) limit: usize,
    /// The query changed and a search should be sent.
    pub(super) edited: bool,
    /// Sequence number of the latest query, and of the one whose results are shown.
    pub(super) seq: u64,
    pub(super) shown_seq: u64,
    pub(super) results: Vec<Hit>,
    /// The latest apps and tabs, and those matching the query, listed above `results`.
    pub(super) live: Option<Live>,
    pub(super) live_hits: Vec<Item>,
    pub(super) list: ListState,
    pub(super) latency_ms: Option<f64>,
    pub(super) status: Option<String>,
    pub(super) error: Option<String>,
    /// The results shown come from names and text only: the model is still loading.
    pub(super) semantic_pending: bool,
    /// Why results by meaning are missing from the last answer.
    pub(super) semantic_error: Option<String>,
    /// When to send the query again to get results by meaning.
    retry_at: Option<Instant>,
    /// The search that asked the same query again; its answer keeps the focus.
    retried_seq: u64,
    /// The focused result's text, and which result and passage it was loaded for.
    pub(super) document: Option<Document>,
    pub(super) document_for: Option<(PathBuf, Option<usize>)>,
    /// Where the document was last drawn, for the wheel and page keys.
    pub(super) preview_area: Rect,
}

impl App {
    pub(super) fn new(history: History, limit: usize) -> Self {
        Self {
            query: String::new(),
            history,
            browsing: None,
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
            semantic_pending: false,
            semantic_error: None,
            retry_at: None,
            retried_seq: 0,
            document: None,
            document_for: None,
            preview_area: Rect::default(),
        }
    }

    /// Loads the focused result's text when the focus or its passage changed.
    pub(super) fn sync_document(&mut self, load: impl FnOnce(&Hit) -> Option<String>) {
        let wanted = self.selected().map(|h| (h.path.clone(), h.start_byte));
        if wanted == self.document_for {
            return;
        }
        self.document = self
            .selected()
            .and_then(|hit| load(hit).map(|text| Document::new(hit, text)));
        self.document_for = wanted;
    }

    pub(super) fn scroll_preview(&mut self, delta: isize) {
        let height = usize::from(self.preview_area.height);
        if let Some(doc) = &mut self.document {
            doc.scroll(delta, height);
        }
    }

    /// The wheel scrolls the preview when over it, and moves through results elsewhere.
    pub(super) fn mouse(&mut self, mouse: MouseEvent) {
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
    pub(super) fn selected(&self) -> Option<&Hit> {
        let i = self.list.selected()?.checked_sub(self.live_hits.len())?;
        self.results.get(i)
    }

    /// The focused app or tab, if the focus is on one.
    pub(super) fn selected_live(&self) -> Option<&Item> {
        self.live_hits.get(self.list.selected()?)
    }

    pub(super) fn set_live(&mut self, live: Live) {
        self.live = Some(live);
        self.match_live();
    }

    /// Re-matches apps and tabs against the query, keeping the focus on the same file
    /// when the number of rows above it changes.
    pub(super) fn match_live(&mut self) {
        let before = (self.list.selected(), self.live_hits.len());
        self.live_hits = match &self.live {
            Some(live) if !self.query.trim().is_empty() => live.search(&self.query),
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
    pub(super) fn terms(&self) -> Vec<String> {
        self.query
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.chars().count() >= 2 && !is_stopword(w))
            .map(str::to_lowercase)
            .collect()
    }

    pub(super) fn receive(&mut self, seq: u64, answer: Result<Response, String>) {
        if seq < self.shown_seq {
            return;
        }
        self.shown_seq = seq;
        match answer {
            Ok(r) => {
                self.latency_ms = r.timings.client_total_ms;
                self.semantic_pending = r.semantic_pending;
                self.semantic_error = r.semantic_error;
                self.retry_at = r.semantic_pending.then(|| Instant::now() + RETRY);
                let focused = self.selected().map(|hit| hit.path.clone());
                let on_live = self.selected_live().is_some();
                self.results = r.results;
                let kept = match focused {
                    _ if seq != self.retried_seq => None,
                    _ if on_live => self.list.selected(),
                    Some(path) => self
                        .results
                        .iter()
                        .position(|hit| hit.path == path)
                        .map(|i| i + self.live_hits.len()),
                    None => None,
                };
                self.list
                    .select(kept.or((!self.results.is_empty()).then_some(0)));
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        let text: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        self.query.push_str(&text);
        self.browsing = None;
        self.edited = true;
    }

    /// One key per action. Ctrl-C also quits, as every terminal program must.
    pub(super) fn key(&mut self, key: KeyEvent) -> Step {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // Terminals report Option as Alt, or as Meta when set to "use Option as Meta".
        let option = key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::META);
        let typing = matches!(
            key.code,
            KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Esc
        );
        if typing && !ctrl {
            self.browsing = None;
        }
        let browsing = self.browsing.is_some();
        match key.code {
            KeyCode::Char('c') if ctrl => {
                self.history.record(&self.query);
                return Step::Exit(Exit::Quit);
            }
            KeyCode::Char('s') if ctrl => return Step::Exit(Exit::Folders),
            KeyCode::Char('o') if ctrl => return Step::Reveal,
            KeyCode::Esc if self.query.is_empty() => return Step::Exit(Exit::Quit),
            KeyCode::Esc => self.clear(),
            KeyCode::Up if option => self.scroll_preview(-SCROLL_STEP),
            KeyCode::Down if option => self.scroll_preview(SCROLL_STEP),
            KeyCode::Up if self.query.is_empty() || browsing => self.history_older(),
            KeyCode::Down if browsing => self.history_newer(),
            KeyCode::Up => self.list.select_previous(),
            KeyCode::Down => self.list.select_next(),
            KeyCode::Enter => return Step::Open,
            KeyCode::Backspace if option => self.delete_word(),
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
    pub(super) fn clear(&mut self) {
        if !self.results.is_empty() {
            self.history.record(&self.query);
        }
        self.query.clear();
        self.edited = true;
    }

    pub(super) fn delete_word(&mut self) {
        let trimmed = self.query.trim_end().len();
        let cut = self.query[..trimmed].rfind(' ').map_or(0, |i| i + 1);
        self.query.truncate(cut);
        self.edited = true;
    }

    pub(super) fn history_older(&mut self) {
        if let Some(i) = self.history.older(self.browsing) {
            self.browsing = Some(i);
            self.query = self.history.entries[i].clone();
            self.edited = true;
        }
    }

    pub(super) fn history_newer(&mut self) {
        self.browsing = self.browsing.and_then(|i| self.history.newer(i));
        self.query = self
            .browsing
            .map_or_else(String::new, |i| self.history.entries[i].clone());
        self.edited = true;
    }

    /// The search to send after an edit. An empty query clears the results instead.
    pub(super) fn take_search(&mut self, now: Instant) -> Option<Job> {
        let retry = self.retry_at.is_some_and(|at| at <= now);
        let edited = std::mem::take(&mut self.edited);
        if !edited && !retry {
            return None;
        }
        self.seq += 1;
        if edited {
            self.status = None;
        } else {
            self.retried_seq = self.seq;
        }
        self.retry_at = None;
        self.match_live();
        if self.query.trim().is_empty() {
            self.shown_seq = self.seq;
            self.semantic_pending = false;
            self.semantic_error = None;
            self.results.clear();
            self.list.select(None);
            self.latency_ms = None;
            return None;
        }
        let request = Request {
            version: 1,
            query: self.query.clone(),
            mode: Mode::Hybrid,
            limit: self.limit,
            directory: None,
            file_type: None,
            partial: true,
        };
        Some((self.seq, request))
    }

    pub(super) fn open(&mut self) {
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
            self.status = Some(match platform::open(&path).status() {
                Ok(s) if s.success() => format!("Opened {}", file_name(&path)),
                _ => format!("Could not open {}", path.display()),
            });
        }
    }

    pub(super) fn reveal(&mut self) {
        self.history.record(&self.query);
        let path = match self.selected_live() {
            Some(Item::App { path, .. }) => Some(path.clone()),
            Some(Item::Tab { .. }) => None,
            None => self.selected().map(|h| h.path.clone()),
        };
        if let Some(path) = path {
            let _ = platform::reveal(&path).status();
            self.status = Some(format!("Revealed {}", file_name(&path)));
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::tui) fn app() -> App {
        App::new(History::default(), 10)
    }

    pub(in crate::tui) fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Step {
        app.key(KeyEvent::new(code, modifiers))
    }

    pub(in crate::tui) fn typed(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c), KeyModifiers::NONE);
        }
    }

    #[test]
    fn typing_sends_one_search_per_edit_and_empty_clears() {
        let mut app = app();
        typed(&mut app, "lease");
        let (seq, request) = app.take_search(Instant::now()).unwrap();
        assert_eq!(
            (seq, request.query.as_str(), request.limit),
            (1, "lease", 10)
        );
        assert!(app.take_search(Instant::now()).is_none());

        press(&mut app, KeyCode::Backspace, KeyModifiers::ALT);
        assert!(app.take_search(Instant::now()).is_none());
        assert_eq!(app.shown_seq, app.seq);
    }

    fn answer(semantic_pending: bool) -> Response {
        Response {
            version: 1,
            generation: 1,
            results: Vec::new(),
            timings: crate::search::Timings::default(),
            semantic_pending,
            semantic_error: None,
        }
    }

    #[test]
    fn a_search_answered_before_the_model_loads_is_asked_again() {
        let mut app = app();
        typed(&mut app, "lease");
        let (seq, request) = app.take_search(Instant::now()).unwrap();
        assert!(request.partial);
        app.receive(seq, Ok(answer(true)));
        assert!(app.semantic_pending);
        assert!(app.take_search(Instant::now()).is_none(), "not at once");
        let (seq, request) = app.take_search(Instant::now() + RETRY).unwrap();
        assert_eq!(request.query, "lease");

        app.receive(seq, Ok(answer(false)));
        assert!(!app.semantic_pending);
        assert!(app.take_search(Instant::now() + RETRY).is_none());
    }

    #[test]
    fn stale_answers_are_dropped() {
        let mut app = app();
        let response = Response {
            version: 1,
            generation: 2,
            results: Vec::new(),
            timings: crate::search::Timings::default(),
            semantic_pending: false,
            semantic_error: None,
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
        assert!(app.take_search(Instant::now()).is_some());
    }
}
