//! The full-screen indexing view: a gauge, counts, time left, and the current file.

use crate::{
    ingest::Status,
    ui::{ACCENT, DIM, SELECTED, clock, elide_front, header, panel, thousands, tilde},
};
use anyhow::Result;
use ratatui::{
    Frame,
    crossterm::event::{self, Event, KeyCode, KeyModifiers},
    layout::{Constraint, Layout, Rect},
    style::{Style, Stylize},
    text::Line,
    widgets::{Gauge, Padding, Paragraph},
};
use std::{
    path::Path,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

/// Runs `job` on a worker thread while showing its progress full screen. `estimate`
/// (files to walk) gives the walk a percentage; reading documents always has one, with
/// time left. Ctrl-C exits the process: published batches stay searchable and the next
/// run resumes.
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
            terminal.draw(|f| draw(f, home, &current, estimate, started.elapsed()))?;
            if event::poll(Duration::from_millis(100))?
                && let Event::Key(key) = event::read()?
                && key.modifiers.contains(KeyModifiers::CONTROL)
                && key.code == KeyCode::Char('c')
            {
                ratatui::restore();
                eprintln!(
                    "Indexing stopped. Files indexed so far stay searchable; \
                     run `rove index` to finish."
                );
                // The worker can't be interrupted mid-file; what it has published stays.
                #[allow(clippy::exit, reason = "Ctrl-C must quit now, not after the file")]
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

fn draw(f: &mut Frame, home: &Path, s: &Status, estimate: Option<usize>, elapsed: Duration) {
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
    let (ratio, counted) = measure(s, estimate);
    draw_gauge(f, Rect { height: 1, ..gauge }, s, ratio);
    f.render_widget(Paragraph::new(counted), counts);
    f.render_widget(Paragraph::new(time_line(s, ratio, elapsed)), timing);
    let path = if s.saving {
        "Writing the index…".to_owned()
    } else if s.path.as_os_str().is_empty() {
        "Starting…".to_owned()
    } else {
        let width = usize::from(current.width.saturating_sub(2));
        elide_front(&tilde(&s.path, Some(home)), width)
    };
    f.render_widget(Paragraph::new(path.fg(DIM)), current);
    let hint = " ^C stop (files indexed so far stay searchable; `rove index` continues)";
    f.render_widget(Paragraph::new(hint).fg(DIM), footer);
}

/// The share done and the counts line: files found while walking (against `estimate`),
/// then documents read, which is where the time goes.
fn measure(s: &Status, estimate: Option<usize>) -> (Option<f64>, Line<'static>) {
    let share = |done: usize, total: usize| (done as f64 / total as f64).min(1.0);
    if !s.named {
        let of = estimate.map_or(String::new(), |n| format!(" of about {}", thousands(n)));
        let counted = Line::from(vec![
            format!("{}{of}", thousands(s.walked)).bold(),
            " files found".fg(DIM),
        ]);
        return (
            estimate.filter(|&n| n > 0).map(|n| share(s.walked, n)),
            counted,
        );
    }
    let read = s.checked.saturating_sub(s.walked - s.documents);
    let counted = Line::from(vec![
        format!("{} of {}", thousands(read), thousands(s.documents)).bold(),
        " documents read · ".fg(DIM),
        thousands(s.changed).bold(),
        " new or changed · ".fg(DIM),
        thousands(s.chunks).bold(),
        " passages".fg(DIM),
    ]);
    let ratio = if s.documents == 0 {
        1.0
    } else {
        share(read, s.documents)
    };
    (Some(ratio), counted)
}

fn draw_gauge(f: &mut Frame, area: Rect, s: &Status, ratio: Option<f64>) {
    let label = match (s.saving, ratio) {
        (true, _) => "Saving…".to_owned(),
        (false, Some(r)) => format!("{:.0}%", r * 100.0),
        (false, None) => format!("{} files found", thousands(s.walked)),
    };
    let gauge = Gauge::default()
        .ratio(if s.saving { 1.0 } else { ratio.unwrap_or(0.0) })
        .label(label.bold())
        .gauge_style(Style::new().fg(ACCENT).bg(SELECTED));
    f.render_widget(gauge, area);
}

/// "Elapsed 1:02 · about 3:10 left", with the estimate only once it means something.
fn time_line(s: &Status, ratio: Option<f64>, elapsed: Duration) -> Line<'static> {
    let left = ratio
        .filter(|&r| s.named && (0.02..1.0).contains(&r) && !s.saving)
        .map(|r| elapsed.mul_f64((1.0 - r) / r));
    let mut spans = vec!["Elapsed ".fg(DIM), clock(elapsed).bold()];
    if let Some(left) = left {
        spans.extend(["  ·  about ".fg(DIM), clock(left).bold(), " left".fg(DIM)]);
    }
    if s.named {
        spans.push("  ·  every name is indexed".fg(DIM));
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_left_appears_once_progress_is_measurable() {
        let at = |checked| Status {
            checked,
            named: true,
            ..Status::default()
        };
        let text = |line: Line| line.to_string();
        let minute = Duration::from_secs(60);
        assert_eq!(
            text(time_line(&at(1), Some(0.01), minute)),
            "Elapsed 1:00  ·  every name is indexed"
        );
        assert_eq!(
            text(time_line(&at(25), Some(0.25), minute)),
            "Elapsed 1:00  ·  about 3:00 left  ·  every name is indexed"
        );
        let walking = Status::default();
        assert_eq!(text(time_line(&walking, Some(0.5), minute)), "Elapsed 1:00");
    }

    fn screen(status: &Status, estimate: Option<usize>) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 15)).unwrap();
        terminal
            .draw(|f| {
                let home = Path::new("/Users/me");
                draw(f, home, status, estimate, Duration::from_secs(30));
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        buffer
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect()
    }

    #[test]
    fn the_walk_shows_files_found_without_time_left() {
        let status = Status {
            walked: 1500,
            checked: 400,
            path: "/Users/me/Music/song.mp3".into(),
            ..Status::default()
        };
        let shown = screen(&status, Some(3000));
        for expected in ["50%", "1,500 of about 3,000 files found", "Elapsed 0:30 "] {
            assert!(shown.contains(expected), "missing {expected:?}");
        }
        assert!(!shown.contains("left "), "no time left while walking");
        let without_estimate = screen(&status, None);
        assert_eq!(
            without_estimate.matches("1,500 files found").count(),
            2,
            "gauge and count"
        );
    }

    #[test]
    fn the_screen_shows_counts_and_the_current_file() {
        let status = Status {
            walked: 3000,
            documents: 2468,
            checked: 532 + 1234,
            changed: 56,
            chunks: 789,
            named: true,
            saving: false,
            path: "/Users/me/Documents/lease.pdf".into(),
        };
        let screen = screen(&status, Some(2900));
        for expected in [
            "50%",
            "1,234 of 2,468 documents read",
            "about 0:30 left  ·  every name is indexed",
            "~/Documents/lease.pdf",
        ] {
            assert!(screen.contains(expected), "missing {expected:?}");
        }
    }
}
