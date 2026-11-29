//! Drawing the search screen: the query box, the result list with apps and tabs above
//! the files, and the preview of whatever is focused.

use super::app::App;
use crate::{
    live::{self, Browser, Item, Live, Refusal},
    preview::highlight,
    search::Hit,
    ui::{ACCENT, DIM, SELECTED, elide_front, file_name, tilde},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    text::{Line, Span, Text},
    widgets::{Block, BorderType, List, ListItem, Paragraph, Wrap},
};
use std::path::{Path, PathBuf};

pub(super) fn draw(f: &mut Frame, app: &mut App) {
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
            "↑ history   ^S folders   esc quit".into()
        }
        None if app.query.is_empty() => "type to search   ^S folders   esc quit".into(),
        None => "↑↓ move   ⌥↑↓ scroll preview   ⏎ open   ^O reveal   esc clear".into(),
    }
}

fn draw_input(f: &mut Frame, app: &App, area: Rect) {
    let right = match (app.latency_ms, &app.error) {
        (_, Some(_)) => " error ".to_owned(),
        (Some(ms), _) if app.semantic_pending => format!(
            " {} results · {ms:.0} ms · by name and text; meaning is loading… ",
            app.results.len()
        ),
        (Some(ms), _) if let Some(why) = &app.semantic_error => format!(
            " {} results · {ms:.0} ms · by name and text; {why} ",
            app.results.len()
        ),
        (Some(ms), _) => format!(" {} results · {ms:.0} ms ", app.results.len()),
        (None, _) => String::new(),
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
            let count = match tabs.len() {
                1 => "1 open tab".to_owned(),
                n => format!("{n} open tabs"),
            };
            let mut lines = vec![Line::from(count.fg(DIM))];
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
            let at = format!(" {}% · ⌥↑↓ scroll ", doc.position(height));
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
    use crate::tui::app::tests::{app, press, typed};
    use ratatui::crossterm::event::{KeyCode, KeyModifiers, MouseEvent, MouseEventKind};
    use std::time::{Duration, Instant};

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
            #[allow(clippy::print_stdout, reason = "ROVE_SHOW asks to see the screen")]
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
        assert!(rows.iter().any(|r| r.contains("% · ⌥↑↓ scroll")));

        press(&mut app, KeyCode::Down, KeyModifiers::ALT);
        press(&mut app, KeyCode::Down, KeyModifiers::META);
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
    fn results_by_name_and_text_say_whether_meaning_is_loading_or_failed() {
        let mut app = app();
        typed(&mut app, "lease");
        app.take_search(Instant::now());
        app.latency_ms = Some(3.);
        app.semantic_pending = true;
        let rows = screen(&mut app);
        assert!(
            rows[2].contains("0 results · 3 ms · by name and text; meaning is loading…"),
            "{}",
            rows[2]
        );
        app.semantic_pending = false;
        let rows = screen(&mut app);
        assert!(rows[2].contains("0 results · 3 ms ╯"), "{}", rows[2]);
        app.semantic_error = Some("cannot load the model".into());
        let rows = screen(&mut app);
        let expected = "0 results · 3 ms · by name and text; cannot load the model ╯";
        assert!(rows[2].contains(expected), "{}", rows[2]);
    }

    fn hit(path: &str) -> Hit {
        serde_json::from_value(serde_json::json!({
            "path": path, "excerpt": null, "excerpt_truncated": false,
            "start_byte": null, "end_byte": null, "page": null, "page_end": null,
            "size": 10, "modified_unix_ms": 0, "content_hash": "", "stale": false,
            "matched_by": ["name"],
        }))
        .unwrap()
    }

    fn answer(paths: &[&str], semantic_pending: bool) -> crate::search::Response {
        crate::search::Response {
            version: 1,
            generation: 1,
            results: paths.iter().map(|p| hit(p)).collect(),
            timings: crate::search::Timings::default(),
            semantic_pending,
            semantic_error: None,
        }
    }

    #[test]
    fn the_answer_once_the_model_loads_keeps_the_focus_on_the_same_file() {
        let mut app = app();
        typed(&mut app, "lease");
        let (seq, _) = app.take_search(Instant::now()).unwrap();
        app.receive(seq, Ok(answer(&["/a/lease.txt", "/a/rent.txt"], true)));
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
        let focused = |rows: &[String]| rows.iter().find(|r| r.contains('▌')).cloned();
        assert!(focused(&screen(&mut app)).unwrap().contains("rent.txt"));

        let (seq, _) = app
            .take_search(Instant::now() + Duration::from_secs(1))
            .unwrap();
        let reordered = ["/a/tenancy.pdf", "/a/lease.txt", "/a/rent.txt"];
        app.receive(seq, Ok(answer(&reordered, false)));
        let rows = screen(&mut app);
        assert!(focused(&rows).unwrap().contains("rent.txt"), "{rows:#?}");

        typed(&mut app, "s");
        let (seq, _) = app.take_search(Instant::now()).unwrap();
        app.receive(seq, Ok(answer(&reordered, false)));
        assert!(
            focused(&screen(&mut app)).unwrap().contains("tenancy.pdf"),
            "a new query"
        );
    }

    #[test]
    fn apps_and_tabs_are_listed_above_files_and_keep_the_focus_steady() {
        let mut app = app();
        typed(&mut app, "git");
        app.take_search(Instant::now());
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
    }

    #[test]
    fn a_browser_lists_its_tabs_or_says_why_it_cant() {
        let mut app = app();
        typed(&mut app, "chrome");
        app.take_search(Instant::now());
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
        assert!(rows.iter().any(|r| r.contains("1 open tab")));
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
