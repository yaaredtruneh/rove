//! Answering a query: three branches ranked independently, then fused.
//!
//! - **name**: filename matching ([`crate::names`]); finds files you can name.
//! - **text**: BM25 keyword search over the extracted text ([`crate::fulltext`]).
//! - **semantic**: the query's embedding against every passage vector; finds passages
//!   about the query even when they share no words with it.
//!
//! In hybrid mode the branches run in parallel and their rankings are combined with
//! weighted reciprocal-rank fusion ([`fuse`]). Ranks, not scores, are fused because the
//! three scores are on unrelated scales.

pub use crate::snapshot::{File, Passage, Snapshot};
use crate::{
    chunk, elapsed_ms, excerpt,
    fulltext::FullText,
    model::{self, DIM, Model},
    names::words,
    store,
    vector::{dot, dot_i8, quantize},
};
use anyhow::{Result, anyhow, bail, ensure};
use clap::ValueEnum;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    path::{Path, PathBuf},
    sync::mpsc,
    thread::{Scope, ScopedJoinHandle},
    time::Instant,
};

/// Which branches answer a query.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Filenames only.
    Name,
    /// Keywords only.
    Text,
    /// Meaning only.
    Semantic,
    /// All three, fused.
    #[default]
    Hybrid,
}

/// A query, as sent to the daemon.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Protocol version; only 1 exists.
    pub version: u32,
    pub query: String,
    pub mode: Mode,
    /// Results to return, 1–100.
    pub limit: usize,
    /// Only files under this absolute folder.
    pub directory: Option<PathBuf>,
    /// Only files with this extension (lowercase, no dot).
    pub file_type: Option<String>,
    /// In hybrid mode, answer by name and text while the model is still loading
    /// instead of waiting for it; the response says so with `semantic_pending`.
    #[serde(default)]
    pub partial: bool,
}

impl Request {
    /// Rejects requests the engine should never see; the daemon is reachable by any
    /// local process of this user.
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

/// One result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hit {
    /// The path, lossily converted to UTF-8 for display.
    pub path: PathBuf,
    /// The exact path bytes in hex, present only when the path is not valid UTF-8.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_bytes_hex: Option<String>,
    /// Up to 2,000 characters of the best passage; None for name-only matches.
    pub excerpt: Option<String>,
    pub excerpt_truncated: bool,
    /// Byte range of the excerpt in the file's extracted text.
    pub start_byte: Option<usize>,
    pub end_byte: Option<usize>,
    /// PDF pages the excerpt spans.
    pub page: Option<u32>,
    pub page_end: Option<u32>,
    pub size: u64,
    pub modified_unix_ms: u64,
    pub content_hash: String,
    /// The last index attempt failed; the content shown is from an older version.
    pub stale: bool,
    /// Branches that found this file: "name", "text", "semantic".
    pub matched_by: Vec<String>,
}

impl Hit {
    /// The path exactly as on disk, even when it is not valid UTF-8.
    pub fn exact_path(&self) -> Result<PathBuf> {
        let Some(hex) = &self.path_bytes_hex else {
            return Ok(self.path.clone());
        };
        ensure!(hex.len().is_multiple_of(2), "odd-length hex path");
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(store::from_bytes(bytes))
    }
}

/// Where the time went, in milliseconds.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Timings {
    pub name_ms: f64,
    pub text_ms: f64,
    pub embedding_ms: f64,
    pub vector_ms: f64,
    pub merge_ms: f64,
    pub engine_total_ms: f64,
    /// Round trip as seen by the client, filled in by the client.
    pub client_total_ms: Option<f64>,
    /// Time spent picking up a new index generation before searching.
    pub reload_ms: f64,
}

/// The daemon's answer.
#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub version: u32,
    /// The index generation the results come from.
    pub generation: u64,
    pub results: Vec<Hit>,
    pub timings: Timings,
    /// The model was still loading, so results come from names and text only.
    #[serde(default)]
    pub semantic_pending: bool,
    /// Why results by meaning are missing; the results come from names and text only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic_error: Option<String>,
}

/// A ranked file from one branch.
#[derive(Debug, Clone)]
pub struct Candidate {
    /// Index into [`Snapshot::files`].
    pub file: usize,
    pub score: f32,
    /// Index into [`Snapshot::passages`] of the passage that matched, if any.
    pub passage: Option<usize>,
}

/// Best score first; ties by file order, so results are deterministic.
fn order(a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
    b.score.total_cmp(&a.score).then(a.file.cmp(&b.file))
}

/// Words ignored when counting a query's content words and highlighting.
pub const ENGLISH_STOPWORDS: &[&str] = &[
    "a", "about", "am", "an", "and", "are", "as", "at", "be", "been", "by", "did", "do", "does",
    "for", "from", "had", "has", "have", "how", "i", "in", "is", "it", "its", "me", "my", "of",
    "on", "or", "our", "should", "that", "the", "their", "this", "to", "was", "we", "were", "what",
    "when", "where", "which", "who", "why", "with", "you", "your",
];

/// Whether `word` is in [`ENGLISH_STOPWORDS`], ignoring case.
pub fn is_stopword(word: &str) -> bool {
    ENGLISH_STOPWORDS.contains(&word.to_lowercase().as_str())
}

/// The name branch: top `k` allowed files by filename match.
pub fn names(s: &Snapshot, query: &str, allowed: &[bool], k: usize) -> Vec<Candidate> {
    to_candidates(s.names.search(query, allowed, k))
}

/// The text branch: top `k` allowed files by BM25.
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
    Ok(to_candidates(ft.search(s, query, allowed, k)?))
}

fn to_candidates(ranked: Vec<(usize, f32)>) -> Vec<Candidate> {
    ranked
        .into_iter()
        .map(|(file, score)| Candidate {
            file,
            score,
            passage: None,
        })
        .collect()
}

/// Passages per scan thread; below this, one thread is faster than spawning more.
const SCAN_SLICE: usize = 32 * 1024;
const SCAN_THREADS: usize = 4;
/// Files rescored exactly, per result wanted.
const RESCORE: usize = 4;

/// The semantic branch: exact top `k` files by their best passage. An int8 scan ranks
/// every passage; the best `RESCORE × k` files are then rescored exactly over all of
/// their passages, which recovers the f32 ranking at a fraction of the cost.
pub fn semantic(s: &Snapshot, q: &[f32], allowed: &[bool], k: usize) -> Vec<Candidate> {
    let scores = scan(s, q, allowed);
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
                    score: dot(q, s.vector(i)),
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

/// Approximate score of every passage (int8), in parallel; disallowed ones get -∞.
fn scan(s: &Snapshot, q: &[f32], allowed: &[bool]) -> Vec<f32> {
    let codes = s.vectors.codes().as_chunks::<DIM>().0;
    let scales = s.vectors.scales();
    let (query, query_scale) = quantize(q);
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
                        *o = dot_i8(query, &codes[i]) as f32 * query_scale * scales[i];
                    }
                }
            });
        }
    });
    scores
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

/// Damps the difference between adjacent ranks; smaller trusts the top ranks more.
const RRF_K: f32 = 30.;

/// Weighted reciprocal-rank fusion of named branch rankings, for a query with `words`
/// content words. Returns the top `k` files with the branches that found each.
pub fn fuse(
    branches: &[(&str, Vec<Candidate>)],
    words: usize,
    k: usize,
) -> Vec<(Candidate, Vec<String>)> {
    let mut merged: HashMap<usize, (Candidate, Vec<String>)> = HashMap::new();
    for (mode, list) in branches {
        let mut seen = HashSet::new();
        let unique = list.iter().filter(|c| seen.insert(c.file));
        for (rank, c) in unique.enumerate() {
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
        }
    }
    let mut result: Vec<_> = merged.into_values().collect();
    result.sort_unstable_by(|a, b| order(&a.0, &b.0));
    result.truncate(k);
    result
}

/// Builds the result for a fused candidate. With `excerpt` (query terms and, for
/// semantic queries, the query vector), picks the passage to show.
fn hit(
    s: &Snapshot,
    conn: &Connection,
    c: &Candidate,
    matched_by: Vec<String>,
    excerpt: Option<(&[String], Option<&[f32]>)>,
) -> Result<Hit> {
    let f = &s.files[c.file];
    let shown = match excerpt {
        Some((terms, q)) => excerpt_of(s, conn, c.file, terms, q)?,
        None => None,
    };
    // Paths with arbitrary Unix bytes use a lossy display string plus reversible bytes.
    let bytes_hex = f.path.to_str().is_none().then(|| {
        store::path_bytes(&f.path)
            .iter()
            .fold(String::new(), |mut hex, b| {
                let _ = write!(hex, "{b:02x}");
                hex
            })
    });
    let (start, end, text) = match shown {
        Some((a, b, text)) => (Some(a), Some(b), Some(text)),
        None => (None, None, None),
    };
    Ok(Hit {
        path: PathBuf::from(f.path.to_string_lossy().as_ref()),
        path_bytes_hex: bytes_hex,
        excerpt_truncated: text.as_ref().is_some_and(|t| t.chars().count() > 2000),
        excerpt: text.map(|t| t.chars().take(2000).collect()),
        start_byte: start,
        end_byte: end,
        page: start.and_then(|a| chunk::page_of(&f.pages, a, true)),
        page_end: end.and_then(|b| chunk::page_of(&f.pages, b, false)),
        size: f.size,
        modified_unix_ms: f.modified,
        content_hash: f.hash.clone(),
        stale: f.stale,
        matched_by,
    })
}

/// (start, end, text) of the excerpt for `file`, reading its body from the index.
fn excerpt_of(
    s: &Snapshot,
    conn: &Connection,
    file: usize,
    terms: &[String],
    q: Option<&[f32]>,
) -> Result<Option<(usize, usize, String)>> {
    let body: Option<String> = conn
        .prepare_cached("SELECT body FROM files WHERE id=?1")?
        .query_row([s.files[file].id], |r| r.get(0))
        .optional()?;
    let Some(body) = body else {
        return Ok(None);
    };
    let ids = s.passages_of(file);
    let ranges: Vec<_> = ids
        .clone()
        .map(|i| (s.passages[i].start, s.passages[i].end))
        .collect();
    let scores: Vec<f32> = match q {
        Some(q) => ids.map(|i| dot(q, s.vector(i))).collect(),
        None => Vec::new(),
    };
    Ok(excerpt::range(&body, &ranges, terms, &scores).map(|(a, b)| (a, b, body[a..b].to_owned())))
}

/// The embedding model, which loads on another thread while search by name and text
/// already works.
enum Embedder {
    Ready(Box<Model>),
    Loading(mpsc::Receiver<Result<Box<Model>>>),
    /// The model loaded with an identity the index was not built with.
    Changed,
}

/// Loads the model on another thread.
fn load_model(dir: &Path, threads: usize) -> Embedder {
    let dir = dir.join("model");
    let (loaded, loading) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = loaded.send(Model::load(&dir, threads).map(Box::new));
    });
    Embedder::Loading(loading)
}

/// Everything a search needs, loaded once by the daemon.
pub struct Engine {
    model: Embedder,
    /// The model's identity, from its manifest; known before the model loads.
    identity: String,
    pub conn: Connection,
    pub snapshot: Snapshot,
    pub text: FullText,
    /// False while another process is rewriting the full-text index.
    text_current: bool,
    pub dir: PathBuf,
    /// ONNX Runtime threads, for loading the model again after a failed load.
    threads: usize,
}

/// What the branches found, before fusion.
struct Ranked<'a> {
    branches: Vec<(&'a str, Vec<Candidate>)>,
    query_vector: Option<Vec<f32>>,
}

impl Engine {
    /// Loads the model, the current snapshot and the full-text index from `dir`.
    pub fn load(dir: &Path, threads: usize) -> Result<Self> {
        let mut engine = Self::start(dir, threads)?;
        engine.wait_for_model()?;
        Ok(engine)
    }

    /// Maps the current snapshot and opens the full-text index, and starts loading the
    /// model on another thread, so search by name and text works in milliseconds.
    pub fn start(dir: &Path, threads: usize) -> Result<Self> {
        let identity = model::identity(&dir.join("model"))?;
        let model = load_model(dir, threads);
        let conn = store::read(dir)?;
        conn.execute_batch("BEGIN")?;
        let snapshot = Snapshot::open(dir, &conn, &identity)?;
        snapshot.warm();
        let text = FullText::open_or_create(dir)?;
        let text_current = text.sync(&conn, &crate::snapshot::key(&conn, &identity)?)?;
        conn.execute_batch("COMMIT")?;
        Ok(Self {
            model,
            identity,
            conn,
            snapshot,
            text,
            text_current,
            dir: dir.into(),
            threads,
        })
    }

    /// Answers `req` from the newest published generation.
    pub fn search(&mut self, req: &Request) -> Result<Response> {
        req.validate()?;
        let total = Instant::now();
        if req.mode == Mode::Semantic || (req.mode == Mode::Hybrid && !req.partial) {
            self.wait_for_model()?;
        }
        // A read transaction pins metadata, full text, and the mapped generation together.
        self.conn.execute_batch("BEGIN")?;
        let outcome = self.search_pinned(req, total);
        let finish = self.conn.execute_batch("COMMIT");
        let response = outcome?;
        finish?;
        Ok(response)
    }

    fn wait_for_model(&mut self) -> Result<()> {
        let (dir, threads) = (&self.dir, self.threads);
        ready(&mut self.model, &self.identity, true, || {
            load_model(dir, threads)
        })
        .map(drop)
    }

    fn search_pinned(&mut self, req: &Request, total: Instant) -> Result<Response> {
        let mut timings = Timings::default();
        let reload = Instant::now();
        self.refresh()?;
        timings.reload_ms = elapsed_ms(reload);
        let restart = || load_model(&self.dir, self.threads);
        let (model, semantic_error) = choose_model(&mut self.model, &self.identity, req, restart)?;
        let semantic_pending =
            req.mode == Mode::Hybrid && model.is_none() && semantic_error.is_none();
        let s = &self.snapshot;
        let allowed = s.allowed(req);
        let k = (req.limit * 5).max(50).min(s.files.len().max(1));
        let ranked = rank(model, &self.text, s, req, &allowed, k, &mut timings)?;
        let merge = Instant::now();
        let terms = excerpt::query_terms(&req.query);
        let excerpt =
            (req.mode != Mode::Name).then_some((&terms[..], ranked.query_vector.as_deref()));
        let content_words = words(&req.query)
            .filter(|&(a, b)| !is_stopword(&req.query[a..b]))
            .count();
        let results = fuse(&ranked.branches, content_words, req.limit)
            .into_iter()
            .map(|(c, m)| hit(s, &self.conn, &c, m, excerpt))
            .collect::<Result<_>>()?;
        timings.merge_ms = elapsed_ms(merge);
        timings.engine_total_ms = elapsed_ms(total);
        Ok(Response {
            version: 1,
            generation: s.generation,
            results,
            timings,
            semantic_pending,
            semantic_error,
        })
    }

    /// Picks up a newly published generation, and retries the full-text index if it
    /// was being rewritten last time.
    fn refresh(&mut self) -> Result<()> {
        if store::generation(&self.conn)? != self.snapshot.generation {
            self.snapshot = Snapshot::open(&self.dir, &self.conn, &self.identity)?;
            self.snapshot.warm();
            self.text_current = false;
        }
        if !self.text_current {
            let key = crate::snapshot::key(&self.conn, &self.identity)?;
            self.text_current = self.text.sync(&self.conn, &key)?;
        }
        Ok(())
    }
}

/// The model a search uses, if it has loaded, and why it is missing from a partial answer.
/// A complete answer already waited for it, before its transaction.
fn choose_model<'a>(
    model: &'a mut Embedder,
    identity: &str,
    req: &Request,
    restart: impl FnOnce() -> Embedder,
) -> Result<(Option<&'a mut Model>, Option<String>)> {
    if matches!(req.mode, Mode::Name | Mode::Text) {
        return Ok((None, None));
    }
    match ready(model, identity, false, restart) {
        Ok(model) => Ok((model, None)),
        Err(e) if req.partial => Ok((None, Some(format!("{e:#}")))),
        Err(e) => Err(e),
    }
}

/// The model once it has loaded, waiting for it if `wait`. A failed load is an error
/// for the search that finds it, and loading starts over (`restart`), so restoring the
/// model files needs no daemon restart; a changed model does.
fn ready<'a>(
    model: &'a mut Embedder,
    identity: &str,
    wait: bool,
    restart: impl FnOnce() -> Embedder,
) -> Result<Option<&'a mut Model>> {
    if let Embedder::Loading(loading) = model {
        let loaded = if wait {
            loading
                .recv()
                .map_err(|_| anyhow!("the model loader stopped"))
        } else {
            match loading.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return Ok(None),
                other => other.map_err(|_| anyhow!("the model loader stopped")),
            }
        };
        match loaded.and_then(|m| m) {
            Ok(m) if m.identity == identity => *model = Embedder::Ready(m),
            Ok(_) => *model = Embedder::Changed,
            Err(e) => {
                *model = restart();
                bail!("cannot load the model: {e:#}");
            }
        }
    }
    match model {
        Embedder::Ready(m) => Ok(Some(m)),
        Embedder::Changed => bail!("the model changed; restart Rove with `rove stop`"),
        Embedder::Loading(_) => unreachable!("resolved above"),
    }
}

/// Runs the branches `req.mode` asks for, in parallel, recording their timings.
fn rank<'a>(
    model: Option<&'a mut Model>,
    ft: &'a FullText,
    s: &'a Snapshot,
    req: &'a Request,
    allowed: &'a [bool],
    k: usize,
    timings: &mut Timings,
) -> Result<Ranked<'static>> {
    let wants = |modes: &[Mode]| modes.contains(&req.mode);
    std::thread::scope(|scope| {
        let name = wants(&[Mode::Name, Mode::Hybrid])
            .then(|| timed(scope, move || Ok(names(s, &req.query, allowed, k))));
        let text = wants(&[Mode::Text, Mode::Hybrid])
            .then(|| timed(scope, move || text(ft, s, &req.query, allowed, k)));
        let semantic = model.map(|model| {
            scope.spawn(move || -> Result<_> {
                let t = Instant::now();
                let q = model.query(&req.query)?;
                let embedding = elapsed_ms(t);
                let t = Instant::now();
                Ok((semantic(s, &q, allowed, k), q, embedding, elapsed_ms(t)))
            })
        });
        let mut ranked = Ranked {
            branches: Vec::new(),
            query_vector: None,
        };
        if let Some(h) = name {
            let (r, t) = join(h, "filename")?;
            timings.name_ms = t;
            ranked.branches.push(("name", r));
        }
        if let Some(h) = text {
            let (r, t) = join(h, "text")?;
            timings.text_ms = t;
            ranked.branches.push(("text", r));
        }
        if let Some(h) = semantic {
            let (r, q, embedding, scan) = join(h, "semantic")?;
            timings.embedding_ms = embedding;
            timings.vector_ms = scan;
            ranked.query_vector = Some(q);
            ranked.branches.push(("semantic", r));
        }
        Ok(ranked)
    })
}

type Timed<T> = Result<(T, f64)>;

fn timed<'scope, 'env, T: Send + 'scope>(
    scope: &'scope Scope<'scope, 'env>,
    work: impl FnOnce() -> Result<T> + Send + 'scope,
) -> ScopedJoinHandle<'scope, Timed<T>> {
    scope.spawn(move || {
        let t = Instant::now();
        work().map(|r| (r, elapsed_ms(t)))
    })
}

fn join<T>(handle: ScopedJoinHandle<'_, Result<T>>, branch: &str) -> Result<T> {
    handle
        .join()
        .map_err(|_| anyhow!("{branch} worker panicked"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed_load() -> Embedder {
        let (loaded, loading) = mpsc::channel();
        loaded.send(Err(anyhow!("weights are damaged"))).unwrap();
        Embedder::Loading(loading)
    }

    fn still_loading() -> Embedder {
        Embedder::Loading(mpsc::channel().1)
    }

    fn partial_hybrid() -> Request {
        Request {
            version: 1,
            query: "lease".into(),
            mode: Mode::Hybrid,
            limit: 10,
            directory: None,
            file_type: None,
            partial: true,
        }
    }

    #[test]
    fn a_failed_load_leaves_a_partial_answer_without_meaning_and_loads_again() {
        let mut req = partial_hybrid();
        let mut model = failed_load();
        let (found, why) = choose_model(&mut model, "id", &req, still_loading).unwrap();
        assert!(found.is_none());
        assert_eq!(
            why.as_deref(),
            Some("cannot load the model: weights are damaged")
        );
        assert!(matches!(model, Embedder::Loading(_)), "loading again");

        req.partial = false;
        let mut model = failed_load();
        let Err(error) = choose_model(&mut model, "id", &req, still_loading) else {
            panic!("a complete answer needs the model");
        };
        assert!(error.to_string().contains("weights are damaged"));
    }

    #[test]
    fn a_changed_model_asks_for_a_restart_and_is_not_loaded_again() {
        let req = partial_hybrid();
        let mut model = Embedder::Changed;
        let restart = || -> Embedder { panic!("a changed model must not load again") };
        let (found, why) = choose_model(&mut model, "id", &req, restart).unwrap();
        assert!(found.is_none());
        assert!(why.unwrap_or_default().contains("rove stop"));
        assert!(matches!(model, Embedder::Changed));
    }
}
