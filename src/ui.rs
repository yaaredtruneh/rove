//! The look shared by every screen: colors, bordered panels, and how paths, counts
//! and durations are written.

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Padding, Paragraph, Wrap},
};
use std::{path::Path, time::Duration};

/// Borders, titles, the selected mark.
pub const ACCENT: Color = Color::Rgb(122, 162, 247);
/// Secondary text: hints, paths, counts.
pub const DIM: Color = Color::Rgb(110, 115, 135);
/// Highlighted query terms and notes that need attention.
pub const MARK: Color = Color::Rgb(255, 214, 102);
/// Background of the focused row.
pub const SELECTED: Color = Color::Rgb(40, 44, 62);

/// The top panel of a screen: "Rove · title" and a few lines of explanation.
pub fn header(f: &mut Frame, area: Rect, title: &str, text: Vec<Line>) {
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

/// A rounded panel with an accented title.
pub fn panel(title: &str) -> Block<'_> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACCENT))
        .title(Span::styled(
            format!(" {title} "),
            Style::new().fg(ACCENT).bold(),
        ))
}

/// The last path component, or the whole path if there is none.
pub fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// `path` with the home folder written as `~`.
pub fn tilde(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// Keeps the most specific (trailing) path components that fit in `width` columns.
pub fn elide_front(path: &str, width: usize) -> String {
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

/// "m:ss", or "h:mm:ss" from an hour.
pub fn clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn numbers_and_durations() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(clock(Duration::from_secs(65)), "1:05");
        assert_eq!(clock(Duration::from_secs(3725)), "1:02:05");
    }

    #[test]
    fn home_is_written_as_tilde() {
        let home = Path::new("/Users/me");
        assert_eq!(tilde(Path::new("/Users/me/a.md"), Some(home)), "~/a.md");
        assert_eq!(tilde(Path::new("/tmp/a.md"), Some(home)), "/tmp/a.md");
    }
}
