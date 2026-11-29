//! Known-item search quality: each labeled query names the file a person would want,
//! and the score is how high each mode ranks it, plus whether the excerpt shows the
//! labeled passage.

use crate::search::{Engine, Hit, Mode, Request};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

const MODES: [(&str, Mode); 4] = [
    ("name", Mode::Name),
    ("text", Mode::Text),
    ("semantic", Mode::Semantic),
    ("hybrid", Mode::Hybrid),
];
const DEPTH: usize = 10;

#[derive(Deserialize)]
struct Suite {
    corpus: PathBuf,
    queries: Vec<Label>,
}
#[derive(Deserialize, Serialize, Clone)]
struct Label {
    query: String,
    kind: String,
    expected: Vec<String>,
    #[serde(default)]
    highlight: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    note: Option<String>,
}
impl Label {
    fn pending(&self) -> bool {
        self.status.as_deref() == Some("pending")
    }
}
#[derive(Serialize)]
struct Outcome {
    mode: &'static str,
    query: String,
    kind: String,
    pending: bool,
    /// 1-based rank of the first expected file within the top DEPTH, if any.
    rank: Option<usize>,
    /// Whether the expected file's excerpt contains the labeled highlight text.
    highlight_ok: Option<bool>,
    top3: Vec<String>,
    excerpt: Option<String>,
}
#[derive(Default, Serialize)]
struct Score {
    queries: usize,
    success_at_1: f64,
    success_at_3: f64,
    mrr_at_10: f64,
    highlight_checked: usize,
    highlight_ok: usize,
}
fn score<'a>(outcomes: impl Iterator<Item = &'a Outcome>) -> Score {
    let mut s = Score::default();
    for o in outcomes {
        s.queries += 1;
        if let Some(r) = o.rank {
            s.success_at_1 += f64::from(r == 1);
            s.success_at_3 += f64::from(r <= 3);
            s.mrr_at_10 += 1. / r as f64;
        }
        if let Some(ok) = o.highlight_ok {
            s.highlight_checked += 1;
            s.highlight_ok += usize::from(ok);
        }
    }
    let n = s.queries.max(1) as f64;
    s.success_at_1 /= n;
    s.success_at_3 /= n;
    s.mrr_at_10 /= n;
    s
}
fn relative(hit: &Hit, root: &Path) -> String {
    hit.path
        .strip_prefix(root)
        .unwrap_or(&hit.path)
        .to_string_lossy()
        .into_owned()
}

/// Run a labeled known-item suite against an index of its corpus. Prints a
/// readable report to stderr and the full per-query JSON to stdout.
pub fn run(dir: &Path, threads: usize, queries: &Path) -> Result<()> {
    let suite: Suite = serde_json::from_slice(
        &fs::read(queries).with_context(|| format!("cannot read {}", queries.display()))?,
    )?;
    let root = queries
        .parent()
        .unwrap_or(Path::new("."))
        .join(&suite.corpus)
        .canonicalize()
        .context("suite corpus directory not found")?;
    let mut engine = Engine::load(dir, threads)?;
    let mut outcomes = Vec::new();
    for (mode_name, mode) in MODES {
        for label in &suite.queries {
            outcomes.push(outcome(&mut engine, &root, mode_name, mode, label)?);
        }
    }
    let by_mode: BTreeMap<_, _> = MODES
        .iter()
        .map(|&(name, _)| {
            let scored = outcomes.iter().filter(|o| o.mode == name && !o.pending);
            (name, score(scored))
        })
        .collect();
    let mut kinds: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for o in outcomes.iter().filter(|o| o.mode == "hybrid" && !o.pending) {
        kinds.entry(o.kind.clone()).or_default().push(o);
    }
    let by_kind: BTreeMap<_, _> = kinds
        .into_iter()
        .map(|(k, v)| (k, score(v.into_iter())))
        .collect();
    print_report(&suite, &outcomes, &by_mode, &by_kind);
    #[allow(
        clippy::print_stdout,
        reason = "the evaluation report is the command's output"
    )]
    {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "suite": queries,
                "corpus": root,
                "depth": DEPTH,
                "scores": by_mode,
                "hybrid_by_kind": by_kind,
                "outcomes": outcomes,
            }))?
        );
    }
    Ok(())
}

fn outcome(
    engine: &mut Engine,
    root: &Path,
    mode_name: &'static str,
    mode: Mode,
    label: &Label,
) -> Result<Outcome> {
    let response = engine.search(&Request {
        version: 1,
        query: label.query.clone(),
        mode,
        limit: DEPTH,
        directory: Some(root.to_path_buf()),
        file_type: None,
        partial: false,
    })?;
    let paths: Vec<_> = response.results.iter().map(|h| relative(h, root)).collect();
    let position = paths.iter().position(|p| label.expected.contains(p));
    let excerpt = position.and_then(|i| response.results[i].excerpt.clone());
    let highlight_ok = label.highlight.as_ref().zip(position).map(|(h, _)| {
        excerpt
            .as_deref()
            .is_some_and(|e| e.to_lowercase().contains(&h.to_lowercase()))
    });
    Ok(Outcome {
        mode: mode_name,
        query: label.query.clone(),
        kind: label.kind.clone(),
        pending: label.pending(),
        rank: position.map(|i| i + 1),
        highlight_ok,
        top3: paths.into_iter().take(3).collect(),
        excerpt,
    })
}

fn print_report(
    suite: &Suite,
    outcomes: &[Outcome],
    by_mode: &BTreeMap<&str, Score>,
    by_kind: &BTreeMap<String, Score>,
) {
    eprintln!(
        "\n{} queries ({} pending, excluded from scores)\n",
        suite.queries.len(),
        suite.queries.iter().filter(|l| l.pending()).count()
    );
    eprintln!(
        "{:<10} {:>7} {:>7} {:>7} {:>11}",
        "mode", "S@1", "S@3", "MRR@10", "highlight"
    );
    for (name, s) in by_mode {
        eprintln!(
            "{:<10} {:>7.2} {:>7.2} {:>7.2} {:>5}/{:<5}",
            name, s.success_at_1, s.success_at_3, s.mrr_at_10, s.highlight_ok, s.highlight_checked
        );
    }
    eprintln!("\nhybrid by query kind");
    for (kind, s) in by_kind {
        eprintln!(
            "  {:<12} n={:<3} S@1 {:.2}  S@3 {:.2}",
            kind, s.queries, s.success_at_1, s.success_at_3
        );
    }
    let misses: Vec<_> = outcomes
        .iter()
        .filter(|o| {
            o.mode == "hybrid"
                && !o.pending
                && (o.rank.is_none_or(|r| r > 3) || o.highlight_ok == Some(false))
        })
        .collect();
    eprintln!(
        "\nhybrid misses (not in top 3, or wrong highlight): {}",
        misses.len()
    );
    for o in &misses {
        let why = match (o.rank, o.highlight_ok) {
            (None, _) => "not in top 10".to_owned(),
            (Some(r), _) if r > 3 => format!("rank {r}"),
            _ => "highlight missing".to_owned(),
        };
        eprintln!(
            "  [{why}] {:?}  top: {}",
            o.query,
            o.top3.first().map_or("-", String::as_str)
        );
    }
}
