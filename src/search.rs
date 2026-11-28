pub use crate::snapshot::{File, Passage, Snapshot};
use crate::{
    bench::elapsed,
    fulltext::{self, FullText},
    model::Model,
    names::words,
    store,
};
use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Instant,
};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Name,
    Text,
    Semantic,
    #[default]
    Hybrid,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: u32,
    pub query: String,
    pub mode: Mode,
    pub limit: usize,
    pub directory: Option<PathBuf>,
    pub file_type: Option<String>,
}
impl Request {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.version == 1, "unsupported protocol version");
        ensure!(
            !self.query.trim().is_empty() && self.query.len() <= 4096,
            "query must contain 1..4096 bytes"
        );
        ensure!((1..=100).contains(&self.limit), "limit must be 1..100");
        if let Some(p) = &self.directory {
            ensure!(p.is_absolute(), "directory filter must be absolute");
        }
        if let Some(t) = &self.file_type {
            ensure!(
                !t.is_empty() && t.len() <= 32 && t.chars().all(|c| c.is_ascii_alphanumeric()),
                "invalid file type"
            );
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hit {
    pub path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_bytes_hex: Option<String>,
    pub excerpt: Option<String>,
    pub excerpt_truncated: bool,
    pub start_byte: Option<usize>,
    pub end_byte: Option<usize>,
    pub page: Option<u32>,
    pub page_end: Option<u32>,
    pub size: u64,
    pub modified_unix_ms: u64,
    pub content_hash: String,
    pub stale: bool,
    pub matched_by: Vec<String>,
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Timings {
    pub name_ms: f64,
    pub text_ms: f64,
    pub embedding_ms: f64,
    pub vector_ms: f64,
    pub merge_ms: f64,
    pub engine_total_ms: f64,
    pub client_total_ms: Option<f64>,
    pub reload_ms: f64,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub version: u32,
    pub generation: u64,
    pub results: Vec<Hit>,
    pub timings: Timings,
}
#[derive(Debug, Clone)]
pub struct Candidate {
    pub file: usize,
    pub score: f32,
    pub passage: Option<usize>,
}
fn order(a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
    b.score.total_cmp(&a.score).then(a.file.cmp(&b.file))
}
pub fn names(s: &Snapshot, query: &str, allowed: &[bool], k: usize) -> Vec<Candidate> {
    s.names
        .search(query, allowed, k)
        .into_iter()
        .map(|(file, score)| Candidate {
            file,
            score,
            passage: None,
        })
        .collect()
}
pub const ENGLISH_STOPWORDS: &[&str] = &[
    "a", "about", "am", "an", "and", "are", "as", "at", "be", "been", "by", "did", "do", "does",
    "for", "from", "had", "has", "have", "how", "i", "in", "is", "it", "its", "me", "my", "of",
    "on", "or", "our", "should", "that", "the", "their", "this", "to", "was", "we", "were", "what",
    "when", "where", "which", "who", "why", "with", "you", "your",
];
pub fn is_stopword(word: &str) -> bool {
    ENGLISH_STOPWORDS.contains(&word.to_lowercase().as_str())
}
pub fn text(
    ft: &FullText,
    s: &Snapshot,
    query: &str,
    allowed: &[bool],
    k: usize,
) -> Result<Vec<Candidate>> {
    if !allowed.iter().any(|&yes| yes) {
        return Ok(Vec::new());
    }
    Ok(ft
        .search(s, query, allowed, k)?
        .into_iter()
        .map(|(file, score)| Candidate {
            file,
            score,
            passage: None,
        })
        .collect())
}
/// Passages per scan thread; below this, one thread is faster than spawning more.
const SCAN_SLICE: usize = 32 * 1024;
const SCAN_THREADS: usize = 4;
const RESCORE: usize = 4;
/// Exact top `k` files by their best passage. An int8 scan ranks every passage; the
/// best `RESCORE × k` files are then rescored exactly over all of their passages.
pub fn semantic(s: &Snapshot, q: &[f32], allowed: &[bool], k: usize) -> Vec<Candidate> {
    const DIM: usize = crate::model::DIM;
    let codes = s.vectors.codes().as_chunks::<DIM>().0;
    let scales = s.vectors.scales();
    let (query, query_scale) = crate::vector::quantize(q);
    let mut scores = vec![f32::NEG_INFINITY; s.passages.len()];
    let slice = s.passages.len().div_ceil(SCAN_THREADS).max(SCAN_SLICE);
    std::thread::scope(|scope| {
        for (n, out) in scores.chunks_mut(slice).enumerate() {
            let base = n * slice;
            let query = &query;
            scope.spawn(move || {
                for (j, o) in out.iter_mut().enumerate() {
                    let i = base + j;
                    if allowed[s.passages[i].file] {
                        *o = crate::vector::dot_i8(query, &codes[i]) as f32
                            * query_scale
                            * scales[i];
                    }
                }
            });
        }
    });
    let mut best: Vec<Option<Candidate>> = vec![None; s.files.len()];
    for (i, (p, &score)) in s.passages.iter().zip(&scores).enumerate() {
        if allowed[p.file] && best[p.file].as_ref().is_none_or(|c| score > c.score) {
            best[p.file] = Some(Candidate {
                file: p.file,
                score,
                passage: Some(i),
            });
        }
    }
    let mut rough: Vec<Candidate> = best.into_iter().flatten().collect();
    let shortlist = (k * RESCORE).min(rough.len());
    if shortlist < rough.len() {
        rough.select_nth_unstable_by(shortlist, order);
        rough.truncate(shortlist);
    }
    let mut top: Vec<Candidate> = rough
        .into_iter()
        .map(|c| {
            s.passages_of(c.file)
                .map(|i| Candidate {
                    file: c.file,
                    score: crate::vector::dot(q, s.vector(i)),
                    passage: Some(i),
                })
                .max_by(|a, b| a.score.total_cmp(&b.score).then(b.passage.cmp(&a.passage)))
                .unwrap_or(c)
        })
        .collect();
    top.sort_unstable_by(order);
    top.truncate(k);
    top
}
/// Relative trust in each branch's ranking for reciprocal-rank fusion, by the number
/// of content words. Keywords decide short queries; meaning decides long ones.
/// Tuned with `benchmarks/tune_fusion.py` and the demo-home suite (docs/SPEC.md §10).
fn weight(mode: &str, words: usize) -> f32 {
    match mode {
        "name" => 2.,
        "text" if words <= 3 => 0.5,
        "text" if words == 4 => 0.4,
        "text" => 0.3,
        _ => 1.,
    }
}
const RRF_K: f32 = 30.;
pub fn fuse(
    branches: &[(&str, Vec<Candidate>)],
    words: usize,
    k: usize,
) -> Vec<(Candidate, Vec<String>)> {
    let mut merged: HashMap<usize, (Candidate, Vec<String>)> = HashMap::new();
    for (mode, list) in branches {
        let mut seen = HashSet::new();
        let mut rank = 0usize;
        for c in list {
            if !seen.insert(c.file) {
                continue;
            }
            let entry = merged.entry(c.file).or_insert_with(|| {
                let mut x = c.clone();
                x.score = 0.;
                (x, Vec::new())
            });
            entry.0.score += weight(mode, words) / (RRF_K + rank as f32 + 1.);
            entry.1.push((*mode).to_string());
            if c.passage.is_some() {
                entry.0.passage = c.passage;
            }
            rank += 1;
        }
    }
    let mut result: Vec<_> = merged.into_values().collect();
    result.sort_unstable_by(|a, b| order(&a.0, &b.0));
    result.truncate(k);
    result
}
/// Distinct analyzed content terms of a query; all terms if every word is a stopword.
pub fn query_terms(query: &str) -> Vec<String> {
    let mut terms = fulltext::query_terms(query, false);
    if terms.is_empty() {
        terms = fulltext::query_terms(query, true);
    }
    terms.sort();
    terms.dedup();
    terms
}
fn distinct_terms(text: &str, terms: &[String]) -> usize {
    let mut found = vec![false; terms.len()];
    for (_, _, t) in fulltext::analyze(text) {
        if let Ok(i) = terms.binary_search(&t) {
            found[i] = true;
        }
    }
    found.iter().filter(|&&x| x).count()
}
fn floor_char(s: &str, mut i: usize) -> usize {
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}
/// Move an excerpt start to the beginning of its sentence (within 200 bytes either way).
fn sentence_start(body: &str, start: usize, end: usize) -> usize {
    if start == 0 {
        return 0;
    }
    // "B.S.E. in" and "Dr. Liu" are not sentence ends: require a lowercase word of 3+.
    let after_boundary = |text: &str, i: usize| {
        let before = &text[..i];
        if before.ends_with('\n') || before.ends_with("? ") || before.ends_with("! ") {
            return true;
        }
        let Some(word) = before.strip_suffix(". ") else {
            return false;
        };
        let last: Vec<char> = word
            .chars()
            .rev()
            .take_while(|c| c.is_alphanumeric())
            .collect();
        last.len() >= 3 && last.iter().all(|c| c.is_lowercase() || c.is_numeric())
    };
    let lo = floor_char(body, start.saturating_sub(200));
    let back = body[lo..start]
        .char_indices()
        .map(|(i, _)| lo + i)
        .chain(std::iter::once(start))
        .rev()
        .find(|&i| after_boundary(body, i));
    let hi = floor_char(body, (start + 200).min(end));
    let found = back.or_else(|| {
        body[start..hi]
            .char_indices()
            .map(|(i, _)| start + i)
            .find(|&i| after_boundary(body, i))
    });
    let Some(mut i) = found else { return start };
    while body[i..].starts_with([' ', '\t', '\n']) && i < end {
        i += 1;
    }
    i
}
/// The passage to show: most distinct query terms, then highest semantic score,
/// then earliest. Without passages, a window around the first term.
pub fn excerpt_range(
    body: &str,
    passages: &[(usize, usize)],
    terms: &[String],
    semantic: &[f32],
) -> Option<(usize, usize)> {
    let mut best: Option<((usize, f32), (usize, usize))> = None;
    for (j, &(a, b)) in passages.iter().enumerate() {
        let Some(slice) = body.get(a..b) else {
            continue;
        };
        let key = (
            distinct_terms(slice, terms),
            semantic.get(j).copied().unwrap_or(0.),
        );
        if best.is_none_or(|(k, _)| key.0 > k.0 || (key.0 == k.0 && key.1 > k.1)) {
            best = Some((key, (a, b)));
        }
    }
    let (a, b) = match best {
        Some((_, range)) => range,
        None => {
            let (a, _, _) = fulltext::analyze(body)
                .into_iter()
                .find(|t| terms.binary_search(&t.2).is_ok())?;
            (a, floor_char(body, (a + 600).min(body.len())))
        }
    };
    Some((sentence_start(body, a, b), b))
}
fn hit(
    s: &Snapshot,
    conn: &Connection,
    c: Candidate,
    matched_by: Vec<String>,
    excerpt: Option<(&[String], Option<&[f32]>)>,
) -> Result<Hit> {
    let f = &s.files[c.file];
    let range = match excerpt {
        Some((terms, q)) => {
            let body: Option<String> = conn
                .prepare_cached("SELECT body FROM files WHERE id=?1")?
                .query_row([f.id], |r| r.get(0))
                .optional()?;
            body.and_then(|body| {
                let ids = s.passages_of(c.file);
                let ranges: Vec<_> = ids
                    .clone()
                    .map(|i| (s.passages[i].start, s.passages[i].end))
                    .collect();
                let scores: Vec<f32> = match q {
                    Some(q) => ids.map(|i| crate::vector::dot(q, s.vector(i))).collect(),
                    None => Vec::new(),
                };
                excerpt_range(&body, &ranges, terms, &scores)
                    .map(|(a, b)| (a, b, body[a..b].to_owned()))
            })
        }
        None => None,
    };
    let page_of = |offset: usize, strict: bool| {
        (!f.pages.is_empty()).then(|| {
            f.pages
                .partition_point(|&p| if strict { p < offset } else { p <= offset })
                as u32
        })
    };
    // Paths with arbitrary Unix bytes use a lossy display string plus reversible bytes.
    let bytes_hex = f.path.to_str().is_none().then(|| {
        store::path_bytes(&f.path)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    });
    Ok(Hit {
        path: PathBuf::from(f.path.to_string_lossy().as_ref()),
        path_bytes_hex: bytes_hex,
        excerpt_truncated: range.as_ref().is_some_and(|r| r.2.chars().count() > 2000),
        excerpt: range.as_ref().map(|r| r.2.chars().take(2000).collect()),
        start_byte: range.as_ref().map(|r| r.0),
        end_byte: range.as_ref().map(|r| r.1),
        page: range.as_ref().and_then(|r| page_of(r.0, false)),
        page_end: range.as_ref().and_then(|r| page_of(r.1, true)),
        size: f.size,
        modified_unix_ms: f.modified,
        content_hash: f.hash.clone(),
        stale: f.stale,
        matched_by,
    })
}
pub struct Engine {
    pub model: Model,
    pub conn: Connection,
    pub snapshot: Snapshot,
    pub text: FullText,
    /// False while another process is rewriting the full-text index.
    text_current: bool,
    pub dir: PathBuf,
}
impl Engine {
    pub fn load(dir: &Path, threads: usize) -> Result<Self> {
        let model = Model::load(&dir.join("model"), threads)?;
        let conn = store::read(dir)?;
        conn.execute_batch("BEGIN")?;
        let snapshot = Snapshot::open(dir, &conn, &model.identity)?;
        let text = FullText::open_or_create(dir)?;
        let text_current = text.sync(&conn, &crate::snapshot::key(&conn, &model.identity)?)?;
        conn.execute_batch("COMMIT")?;
        Ok(Self {
            model,
            conn,
            snapshot,
            text,
            text_current,
            dir: dir.into(),
        })
    }
    pub fn search(&mut self, req: &Request) -> Result<Response> {
        req.validate()?;
        let total = Instant::now();
        let reload = Instant::now();
        // A read transaction pins metadata, FTS, and the mapped generation consistently.
        self.conn.execute_batch("BEGIN")?;
        let outcome = (|| -> Result<Response> {
            let generation: u64 = store::get(&self.conn, "generation")?
                .context("missing generation")?
                .parse()?;
            if generation != self.snapshot.generation {
                self.snapshot = Snapshot::open(&self.dir, &self.conn, &self.model.identity)?;
                self.text_current = false;
            }
            if !self.text_current {
                let key = crate::snapshot::key(&self.conn, &self.model.identity)?;
                self.text_current = self.text.sync(&self.conn, &key)?;
            }
            let reload_ms = elapsed(reload);
            let s = &self.snapshot;
            let allowed = s.allowed(req);
            let k = (req.limit * 5).max(50).min(s.files.len().max(1));
            let model = &mut self.model;
            let conn = &self.conn;
            let ft = &self.text;
            let mut timings = Timings {
                reload_ms,
                ..Default::default()
            };
            let allowed = &allowed;
            let mut query_vector = None;
            let branches = std::thread::scope(|scope| -> Result<Vec<(&str, Vec<Candidate>)>> {
                let name = matches!(req.mode, Mode::Name | Mode::Hybrid).then(|| {
                    scope.spawn(move || {
                        let t = Instant::now();
                        (names(s, &req.query, allowed, k), elapsed(t))
                    })
                });
                let semantic_worker =
                    matches!(req.mode, Mode::Semantic | Mode::Hybrid).then(|| {
                        scope.spawn(move || -> Result<_> {
                            let t = Instant::now();
                            let q = model.query(&req.query)?;
                            let embedding = elapsed(t);
                            let t = Instant::now();
                            let results = semantic(s, &q, allowed, k);
                            Ok((results, q, embedding, elapsed(t)))
                        })
                    });
                let text_worker = matches!(req.mode, Mode::Text | Mode::Hybrid).then(|| {
                    scope.spawn(move || {
                        let t = Instant::now();
                        text(ft, s, &req.query, allowed, k).map(|r| (r, elapsed(t)))
                    })
                });
                let mut branches = Vec::new();
                if let Some(h) = name {
                    let (r, t) = h
                        .join()
                        .map_err(|_| anyhow::anyhow!("filename worker panicked"))?;
                    timings.name_ms = t;
                    branches.push(("name", r));
                }
                if let Some(h) = text_worker {
                    let (r, t) = h
                        .join()
                        .map_err(|_| anyhow::anyhow!("text worker panicked"))??;
                    timings.text_ms = t;
                    branches.push(("text", r));
                }
                if let Some(h) = semantic_worker {
                    let (r, q, e, v) = h
                        .join()
                        .map_err(|_| anyhow::anyhow!("semantic worker panicked"))??;
                    timings.embedding_ms = e;
                    timings.vector_ms = v;
                    query_vector = Some(q);
                    branches.push(("semantic", r));
                }
                Ok(branches)
            })?;
            let t = Instant::now();
            let terms = query_terms(&req.query);
            let excerpt = (req.mode != Mode::Name).then_some((&terms[..], query_vector.as_deref()));
            let content_words = words(&req.query)
                .filter(|&(a, b)| !is_stopword(&req.query[a..b]))
                .count();
            let results = fuse(&branches, content_words, req.limit)
                .into_iter()
                .map(|(c, m)| hit(s, conn, c, m, excerpt))
                .collect::<Result<_>>()?;
            timings.merge_ms = elapsed(t);
            timings.engine_total_ms = elapsed(total);
            Ok(Response {
                version: 1,
                generation: s.generation,
                results,
                timings,
            })
        })();
        let finish = self.conn.execute_batch("COMMIT");
        match outcome {
            Ok(r) => {
                finish?;
                Ok(r)
            }
            Err(e) => {
                let _ = finish;
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn excerpts_prefer_query_terms_then_meaning_and_start_at_sentences() {
        let body = "Intro text here. Daniel studied at Princeton. Computer science was his major. \
                    Later he joined Stripe. He liked computer games.";
        let passages = [(0, 46), (26, 78), (78, body.len())];
        let terms = query_terms("computer science princeton");
        let (a, b) = excerpt_range(body, &passages, &terms, &[]).unwrap();
        assert_eq!(
            &body[a..b],
            "Daniel studied at Princeton. Computer science was his major. "
        );
        let (a, _) = excerpt_range(
            body,
            &passages,
            &query_terms("where did he work"),
            &[0.1, 0.2, 0.9],
        )
        .unwrap();
        assert!(body[a..].starts_with("Later he joined Stripe"));
        assert_eq!(query_terms("what is it"), ["is", "it", "what"]);
        assert_eq!(query_terms("Résumé of my CV"), ["cv", "resum"]);
        assert_eq!(query_terms("robots stopped"), ["robot", "stop"]);
    }
    #[test]
    fn excerpt_without_passages_uses_first_term_and_respects_utf8() {
        let body = format!("{}é Princeton résumé", "intro ".repeat(300));
        let (a, b) = excerpt_range(&body, &[], &query_terms("resume"), &[]).unwrap();
        assert!(body[a..b].contains("résumé"));
        assert!(excerpt_range(&body, &[], &query_terms("absent"), &[]).is_none());
    }
}
