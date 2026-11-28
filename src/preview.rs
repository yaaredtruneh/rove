//! The preview pane's document: the whole extracted text of the focused result,
//! wrapped to the pane and opened at the passage that matched.
//!
//! Wrapping is done here rather than by the widget so the scroll position is a row
//! number that is known exactly, and so only the rows on screen are highlighted: a
//! document can be 8 MiB of text.

use crate::{
    search::Hit,
    store,
    ui::{ACCENT, MARK},
};
use ratatui::{
    style::{Color, Style, Stylize},
    text::{Line, Span},
};
use rusqlite::Connection;
use std::{
    ops::Range,
    path::{Path, PathBuf},
};
use unicode_width::UnicodeWidthChar;

/// Rows shown above the matched passage when a document opens.
const CONTEXT_ROWS: usize = 2;

/// Reads document text from the index, opening it on first use.
pub struct Documents {
    dir: PathBuf,
    conn: Option<Connection>,
}

impl Documents {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            conn: None,
        }
    }

    /// The text of `hit`'s file, or None when it has none or the index can't be read.
    pub fn text(&mut self, hit: &Hit) -> Option<String> {
        if self.conn.is_none() {
            self.conn = store::read(&self.dir).ok();
        }
        let path = hit.exact_path().ok()?;
        store::body(self.conn.as_ref()?, &path)
            .ok()
            .flatten()
            .filter(|text| !text.trim().is_empty())
    }
}

/// One document, wrapped, with a scroll position.
pub struct Document {
    /// The result this shows; a different focused result means a different document.
    pub path: PathBuf,
    text: String,
    passage: Option<Range<usize>>,
    width: usize,
    rows: Vec<Range<usize>>,
    top: usize,
    /// Until the user scrolls, re-wrapping keeps the passage in view.
    scrolled: bool,
}

impl Document {
    pub fn new(hit: &Hit, text: String) -> Self {
        let passage = hit
            .start_byte
            .zip(hit.end_byte)
            .filter(|&(a, b)| a < b && b <= text.len() && text.is_char_boundary(a))
            .map(|(a, b)| a..b);
        Self {
            path: hit.path.clone(),
            text,
            passage,
            width: 0,
            rows: Vec::new(),
            top: 0,
            scrolled: false,
        }
    }

    /// Wraps to `width` columns if that changed since the last call.
    pub fn layout(&mut self, width: usize) {
        let width = width.max(1);
        if width == self.width {
            return;
        }
        let first_byte = self.rows.get(self.top).map_or(0, |r| r.start);
        self.width = width;
        self.rows = wrap(&self.text, width);
        self.top = match (&self.passage, self.scrolled) {
            (Some(p), false) => self.row_of(p.start).saturating_sub(CONTEXT_ROWS),
            _ => self.row_of(first_byte),
        };
    }

    fn row_of(&self, byte: usize) -> usize {
        self.rows
            .partition_point(|r| r.end <= byte)
            .min(self.rows.len().saturating_sub(1))
    }

    /// Moves the view by `delta` rows, keeping a full pane of `height` rows in view.
    pub fn scroll(&mut self, delta: isize, height: usize) {
        let last = self.rows.len().saturating_sub(height);
        self.top = self.top.saturating_add_signed(delta).min(last);
        self.scrolled = true;
    }

    /// How far through the document the view is, as a percentage.
    pub fn position(&self, height: usize) -> usize {
        let last = self.rows.len().saturating_sub(height);
        (self.top * 100).checked_div(last).unwrap_or(100)
    }

    /// The rows on screen. A bar in the margin marks the matched passage, and words
    /// starting with a query term are highlighted.
    pub fn visible(&self, height: usize, terms: &[String]) -> Vec<Line<'_>> {
        let end = (self.top + height).min(self.rows.len());
        self.rows[self.top.min(end)..end]
            .iter()
            .map(|row| {
                let in_passage = self
                    .passage
                    .as_ref()
                    .is_some_and(|p| row.start < p.end && p.start < row.end.max(row.start + 1));
                let bar = if in_passage { "▎ " } else { "  " };
                let mut line = highlight(&self.text[row.clone()], terms);
                line.spans.insert(0, Span::raw(bar).fg(ACCENT));
                line
            })
            .collect()
    }
}

/// Byte ranges of `text`'s rows at `width` columns: lines break at newlines, and long
/// lines at the last space that fits, or mid-word when a word is wider than a row.
/// Trailing spaces stay on the row they end, so every byte belongs to exactly one row.
fn wrap(text: &str, width: usize) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    let mut offset = 0;
    for line in text.split('\n') {
        let mut start = 0;
        let mut columns = 0;
        let mut space = None;
        for (i, c) in line.char_indices() {
            let w = c.width().unwrap_or(0);
            if columns + w > width && i > start {
                let cut = match space {
                    Some(s) if s > start => s,
                    _ => i,
                };
                rows.push(offset + start..offset + cut);
                start = cut;
                columns = line[start..i]
                    .chars()
                    .filter_map(UnicodeWidthChar::width)
                    .sum();
                space = None;
            }
            columns += w;
            if c == ' ' {
                space = Some(i + 1);
            }
        }
        rows.push(offset + start..offset + line.len());
        offset += line.len() + 1;
    }
    rows
}

/// Emphasizes words in `text` that start with any query term, case-insensitively.
pub fn highlight<'a>(text: &'a str, terms: &[String]) -> Line<'a> {
    let mark = Style::new().fg(Color::Black).bg(MARK);
    let mut spans = Vec::new();
    let mut plain_start = 0;
    let mut words = text.char_indices().peekable();
    while let Some((start, c)) = words.next() {
        if !c.is_alphanumeric() {
            continue;
        }
        let mut end = start + c.len_utf8();
        while let Some(&(i, c)) = words.peek() {
            if !c.is_alphanumeric() {
                break;
            }
            end = i + c.len_utf8();
            words.next();
        }
        let word = text[start..end].to_lowercase();
        if terms.iter().any(|t| word.starts_with(t.as_str())) {
            if plain_start < start {
                spans.push(Span::raw(&text[plain_start..start]));
            }
            spans.push(Span::styled(&text[start..end], mark));
            plain_start = end;
        }
    }
    if plain_start < text.len() {
        spans.push(Span::raw(&text[plain_start..]));
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(start: usize, end: usize) -> Hit {
        serde_json::from_value(serde_json::json!({
            "path": "/docs/lease.txt", "excerpt": "x", "excerpt_truncated": false,
            "start_byte": start, "end_byte": end, "page": null, "page_end": null,
            "size": 1, "modified_unix_ms": 0, "content_hash": "", "stale": false,
            "matched_by": ["text"],
        }))
        .unwrap()
    }

    fn rows(text: &str, width: usize) -> Vec<&str> {
        wrap(text, width).into_iter().map(|r| &text[r]).collect()
    }

    #[test]
    fn wraps_at_spaces_newlines_and_inside_long_words() {
        assert_eq!(rows("one two three", 8), ["one two ", "three"]);
        assert_eq!(rows("a\n\nb", 8), ["a", "", "b"]);
        assert_eq!(rows("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(rows("", 4), [""]);
        // Wide characters take two columns.
        assert_eq!(rows("文件文件文", 4), ["文件", "文件", "文"]);
    }

    #[test]
    fn every_byte_is_on_exactly_one_row() {
        let text = "The tenant must give thirty days notice.\n\nA deposit of één month.\n";
        for width in 1..50 {
            let rows = wrap(text, width);
            let covered: usize = rows.iter().map(ExactSizeIterator::len).sum();
            assert_eq!(
                covered + text.matches('\n').count(),
                text.len(),
                "width {width}"
            );
            assert!(rows.windows(2).all(|w| w[0].end <= w[1].start));
        }
    }

    #[test]
    fn opens_at_the_passage_and_scrolls_within_bounds() {
        let text = (0..100)
            .map(|i| format!("line {i}\n"))
            .collect::<Vec<_>>()
            .concat();
        let start = text.find("line 50").unwrap();
        let mut doc = Document::new(&hit(start, start + 7), text);
        doc.layout(20);
        assert_eq!(doc.top, 50 - CONTEXT_ROWS);
        let lines = doc.visible(5, &["line".into()]);
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[2].spans[0].content, "▎ ");
        assert_eq!(lines[1].spans[0].content, "  ");
        doc.scroll(-1000, 10);
        assert_eq!((doc.top, doc.position(10)), (0, 0));
        doc.scroll(1000, 10);
        assert_eq!(doc.position(10), 100);
        assert_eq!(doc.visible(10, &[]).len(), 10);
    }

    #[test]
    fn resizing_keeps_the_reading_position() {
        let text = "word ".repeat(400);
        let mut doc = Document::new(&hit(0, 0), text);
        doc.layout(40);
        doc.scroll(10, 5);
        let byte = doc.rows[doc.top].start;
        doc.layout(25);
        assert!(doc.rows[doc.top].contains(&byte));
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
