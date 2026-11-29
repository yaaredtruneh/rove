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
/// (files to walk) turns the gauge into a percentage with time left. Ctrl-C exits
/// the process: published batches stay searchable and the next run resumes.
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
    let ratio = estimate
        .filter(|&n| n > 0)
        .map(|n| (s.checked as f64 / n as f64).min(1.0));
    draw_gauge(f, Rect { height: 1, ..gauge }, s, ratio);
    let of = estimate.map_or(String::new(), |n| format!(" of {}", thousands(n)));
    let counted = Line::from(vec![
        format!("{}{of}", thousands(s.checked)).bold(),
        " files checked · ".fg(DIM),
        thousands(s.changed).bold(),
        " new or changed · ".fg(DIM),
        thousands(s.chunks).bold(),
        " passages".fg(DIM),
    ]);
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

fn draw_gauge(f: &mut Frame, area: Rect, s: &Status, ratio: Option<f64>) {
    let label = match (s.saving, ratio) {
        (true, _) => "Saving…".to_owned(),
        (false, Some(r)) => format!("{:.0}%", r * 100.0),
        (false, None) => format!("{} files", thousands(s.checked)),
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
        .filter(|&r| r > 0.02 && !s.saving)
        .map(|r| elapsed.mul_f64((1.0 - r) / r));
    let mut spans = vec!["Elapsed ".fg(DIM), clock(elapsed).bold()];
    if let Some(left) = left {
        spans.extend(["  ·  about ".fg(DIM), clock(left).bold(), " left".fg(DIM)]);
    }
    if s.named {
        spans.push("  ·  every file is findable by name".fg(DIM));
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
            ..Status::default()
        };
        let text = |line: Line| line.to_string();
        let minute = Duration::from_secs(60);
        assert_eq!(text(time_line(&at(1), Some(0.01), minute)), "Elapsed 1:00");
        assert_eq!(
            text(time_line(&at(25), Some(0.25), minute)),
            "Elapsed 1:00  ·  about 3:00 left"
        );
    }

    #[test]
    fn the_screen_shows_counts_and_the_current_file() {
        let status = Status {
            checked: 1234,
            changed: 56,
            chunks: 789,
            named: true,
            saving: false,
            path: "/Users/me/Documents/lease.pdf".into(),
        };
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 15)).unwrap();
        terminal
            .draw(|f| {
                let home = Path::new("/Users/me");
                draw(f, home, &status, Some(2468), Duration::from_secs(30));
            })
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        for expected in [
            "50%",
            "1,234 of 2,468 files checked",
            "about 0:30 left  ·  every file is findable by name",
            "~/Documents/lease.pdf",
        ] {
            assert!(screen.contains(expected), "missing {expected:?}");
        }
    }
}
