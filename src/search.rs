use crate::{
    bench::elapsed,
    model::{DIM, Model},
    store,
};
use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use rusqlite::Connection;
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
#[derive(Clone)]
pub struct File {
    pub id: i64,
    pub path: PathBuf,
    pub lower: String,
    pub ext: String,
    pub body: String,
    pub size: u64,
    pub modified: u64,
    pub hash: String,
    pub stale: bool,
    pub pages: Vec<usize>,
}
#[derive(Clone)]
pub struct Passage {
    pub file: usize,
    pub start: usize,
    pub end: usize,
    pub page: Option<u32>,
    pub page_end: Option<u32>,
}
pub struct Snapshot {
    pub generation: u64,
    pub files: Vec<File>,
    pub passages: Vec<Passage>,
    pub vectors: Vec<f32>,
    pub ids: HashMap<i64, usize>,
}
impl Snapshot {
    pub fn load(conn: &Connection, identity: &str) -> Result<Self> {
        ensure!(
            store::get(conn, "model")?.as_deref() == Some(identity),
            "index/model mismatch or empty index; run `rove index PATH...` with a compatible model/data directory"
        );
        let generation = store::get(conn, "generation")?
            .context("missing generation")?
            .parse()?;
        let mut files = Vec::new();
        let mut ids = HashMap::new();
        let mut stmt=conn.prepare("SELECT id,path,ext,body,size,modified,hash,pages,EXISTS(SELECT 1 FROM failures WHERE failures.path=files.path) FROM files ORDER BY path")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let path = store::from_bytes(row.get(1)?);
            let id = row.get(0)?;
            ids.insert(id, files.len());
            files.push(File {
                id,
                path: path.clone(),
                lower: path.to_string_lossy().to_lowercase(),
                ext: row.get(2)?,
                body: row.get(3)?,
                size: u64::try_from(row.get::<_, i64>(4)?)?,
                modified: u64::try_from(row.get::<_, i64>(5)?)?,
                hash: row.get(6)?,
                pages: serde_json::from_str(&row.get::<_, String>(7)?)?,
                stale: row.get(8)?,
            });
        }
        let mut passages = Vec::new();
        let mut vectors = Vec::new();
        let mut stmt = conn.prepare(
            "SELECT file_id,start,end,page,page_end,vector FROM chunks ORDER BY file_id,start",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let file = *ids.get(&id).context("orphan chunk")?;
            let p = Passage {
                file,
                start: usize::try_from(row.get::<_, i64>(1)?)?,
                end: usize::try_from(row.get::<_, i64>(2)?)?,
                page: row.get(3)?,
                page_end: row.get(4)?,
            };
            ensure!(
                files[file].body.get(p.start..p.end).is_some(),
                "invalid chunk offsets"
            );
            vectors.extend(store::decode_vector(&row.get::<_, Vec<u8>>(5)?)?);
            passages.push(p);
        }
        Ok(Self {
            generation,
            files,
            passages,
            vectors,
            ids,
        })
    }
    pub fn allowed(&self, req: &Request) -> Vec<bool> {
        self.files
            .iter()
            .map(|f| {
                req.directory.as_ref().is_none_or(|p| f.path.starts_with(p))
                    && req
                        .file_type
                        .as_ref()
                        .is_none_or(|t| f.ext == t.to_lowercase())
            })
            .collect()
    }
}
#[derive(Debug, Clone)]
pub struct Candidate {
    pub file: usize,
    pub score: f32,
    pub passage: Option<usize>,
    pub range: Option<(usize, usize)>,
}
fn order(a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
    b.score.total_cmp(&a.score).then(a.file.cmp(&b.file))
}
pub fn names(s: &Snapshot, query: &str, allowed: &[bool], k: usize) -> Vec<Candidate> {
    let q = query.to_lowercase();
    let mut result = Vec::new();
    for (i, f) in s.files.iter().enumerate() {
        if !allowed[i] || !f.lower.contains(&q) {
            continue;
        }
        let name = f
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        let score = if name == q {
            3.
        } else if name.starts_with(&q) {
            2.
        } else if name.contains(&q) {
            1.
        } else {
            0.
        };
        result.push(Candidate {
            file: i,
            score,
            passage: None,
            range: None,
        });
    }
    result.sort_unstable_by(order);
    result.truncate(k);
    result
}
pub const ENGLISH_STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "how", "i", "in", "is", "it",
    "my", "of", "on", "or", "the", "to", "was", "what", "with",
];
pub fn is_stopword(word: &str) -> bool {
    ENGLISH_STOPWORDS.contains(&word.to_lowercase().as_str())
}
// Treat user input as literal tokens, never as executable FTS query syntax.
pub fn fts_query(query: &str) -> String {
    if query.len() > 2 && query.starts_with('"') && query.ends_with('"') {
        return format!("\"{}\"", query[1..query.len() - 1].replace('"', "\"\""));
    }
    query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|x| !x.is_empty())
        .filter(|x| !is_stopword(x))
        .map(|x| format!("\"{}\"", x.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ")
}
pub fn text(
    conn: &Connection,
    s: &Snapshot,
    query: &str,
    allowed: &[bool],
    k: usize,
) -> Result<Vec<Candidate>> {
    let expression = fts_query(query);
    if expression.is_empty() {
        return Ok(Vec::new());
    }
    if !allowed.iter().any(|&yes| yes) {
        return Ok(Vec::new());
    }
    // Restrict eligibility inside SQL before LIMIT. With a bound, SQLite keeps a
    // small top-k sorter rather than sorting every match. JSON avoids variable-count
    // SQL parameters when a directory/type filter admits many file IDs.
    let eligible = if allowed.iter().all(|&yes| yes) {
        None
    } else {
        Some(serde_json::to_string(
            &s.files
                .iter()
                .enumerate()
                .filter(|(i, _)| allowed[*i])
                .map(|(_, f)| f.id)
                .collect::<Vec<_>>(),
        )?)
    };
    let mut stmt = conn.prepare("SELECT rowid,bm25(fts) FROM fts WHERE fts MATCH ?1 AND (?2 IS NULL OR rowid IN (SELECT value FROM json_each(?2))) ORDER BY bm25(fts),rowid LIMIT ?3")?;
    let mut rows = stmt.query(rusqlite::params![expression, eligible, k as i64])?;
    let mut highlight =
        conn.prepare("SELECT highlight(fts,0,?2,?3) FROM fts WHERE rowid=?1 AND fts MATCH ?4")?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let Some(&i) = s.ids.get(&id) else {
            continue;
        };
        if !allowed[i] {
            continue;
        }
        let body = &s.files[i].body;
        // Ask the same FTS tokenizer for the first match, including case folding and
        // accent handling. Choose markers absent from the source so offsets stay exact.
        let mut marker = "<rove-match>".to_owned();
        while body.contains(&marker) {
            marker.push('!');
        }
        let end_marker = format!("{marker}/");
        let marked: String = highlight
            .query_row(rusqlite::params![id, marker, end_marker, expression], |r| {
                r.get(0)
            })?;
        let pos = marked.find(&marker).context("FTS match has no highlight")?;
        let mut start = pos.saturating_sub(120);
        while !body.is_char_boundary(start) {
            start -= 1;
        }
        let mut end = (pos + 600).min(body.len());
        while !body.is_char_boundary(end) {
            end -= 1;
        }
        result.push(Candidate {
            file: i,
            score: -(row.get::<_, f64>(1)? as f32),
            passage: None,
            range: Some((start, end)),
        });
        if result.len() == k {
            break;
        }
    }
    Ok(result)
}
pub fn semantic(s: &Snapshot, q: &[f32], allowed: &[bool], k: usize) -> Vec<Candidate> {
    let mut best: Vec<Option<Candidate>> = vec![None; s.files.len()];
    for (i, (p, v)) in s
        .passages
        .iter()
        .zip(s.vectors.as_chunks::<DIM>().0.iter())
        .enumerate()
    {
        if !allowed[p.file] {
            continue;
        }
        let score = crate::dot(q, v);
        if best[p.file].as_ref().is_none_or(|c| score > c.score) {
            best[p.file] = Some(Candidate {
                file: p.file,
                score,
                passage: Some(i),
                range: None,
            });
        }
    }
    let mut top = Vec::with_capacity(k + 1);
    for c in best.into_iter().flatten() {
        if top.len() < k || order(&c, top.last().unwrap()).is_lt() {
            top.push(c);
            top.sort_unstable_by(order);
            top.truncate(k);
        }
    }
    top
}
pub fn fuse(branches: &[(&str, Vec<Candidate>)], k: usize) -> Vec<(Candidate, Vec<String>)> {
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
            entry.0.score += 1. / (60. + rank as f32 + 1.);
            entry.1.push((*mode).to_string());
            if c.passage.is_some() {
                entry.0.passage = c.passage;
            }
            if c.range.is_some() {
                entry.0.range = c.range;
            }
            rank += 1;
        }
    }
    let mut result: Vec<_> = merged.into_values().collect();
    result.sort_unstable_by(|a, b| order(&a.0, &b.0));
    result.truncate(k);
    result
}
fn hit(s: &Snapshot, c: Candidate, matched_by: Vec<String>) -> Hit {
    let f = &s.files[c.file];
    let p = c.passage.map(|i| &s.passages[i]);
    let range = p.map(|p| (p.start, p.end)).or(c.range);
    let page = p.and_then(|p| p.page).or_else(|| {
        range
            .filter(|_| !f.pages.is_empty())
            .map(|(start, _)| f.pages.partition_point(|&p| p <= start) as u32)
    });
    let page_end = p
        .and_then(|p| p.page_end)
        .or_else(|| {
            range
                .filter(|_| !f.pages.is_empty())
                .map(|(_, end)| f.pages.partition_point(|&p| p < end) as u32)
        })
        .or(page);
    // Paths with arbitrary Unix bytes use a lossy display string plus reversible bytes.
    let bytes_hex = f.path.to_str().is_none().then(|| {
        store::path_bytes(&f.path)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    });
    Hit {
        path: PathBuf::from(f.path.to_string_lossy().as_ref()),
        path_bytes_hex: bytes_hex,
        excerpt: range.map(|(a, b)| f.body[a..b].chars().take(2000).collect()),
        excerpt_truncated: range.is_some_and(|(a, b)| f.body[a..b].chars().count() > 2000),
        start_byte: range.map(|r| r.0),
        end_byte: range.map(|r| r.1),
        page,
        page_end,
        size: f.size,
        modified_unix_ms: f.modified,
        content_hash: f.hash.clone(),
        stale: f.stale,
        matched_by,
    }
}
pub struct Engine {
    pub model: Model,
    pub conn: Connection,
    pub snapshot: Snapshot,
    pub dir: PathBuf,
}
impl Engine {
    pub fn load(dir: &Path, threads: usize) -> Result<Self> {
        let model = Model::load(&dir.join("model"), threads)?;
        let conn = store::read(dir)?;
        conn.execute_batch("BEGIN")?;
        let snapshot = Snapshot::load(&conn, &model.identity)?;
        conn.execute_batch("COMMIT")?;
        Ok(Self {
            model,
            conn,
            snapshot,
            dir: dir.into(),
        })
    }
    pub fn search(&mut self, req: &Request) -> Result<Response> {
        req.validate()?;
        let total = Instant::now();
        let reload = Instant::now();
        // A read transaction pins metadata, FTS, and the in-memory generation consistently.
        self.conn.execute_batch("BEGIN")?;
        let outcome = (|| -> Result<Response> {
            let generation: u64 = store::get(&self.conn, "generation")?
                .context("missing generation")?
                .parse()?;
            if generation != self.snapshot.generation {
                self.snapshot = Snapshot::load(&self.conn, &self.model.identity)?;
            }
            let reload_ms = elapsed(reload);
            let s = &self.snapshot;
            let allowed = s.allowed(req);
            let k = (req.limit * 5).max(50).min(s.files.len().max(1));
            let model = &mut self.model;
            let conn = &mut self.conn;
            let mut timings = Timings {
                reload_ms,
                ..Default::default()
            };
            let allowed = &allowed;
            let branches = std::thread::scope(|scope| -> Result<Vec<(&str, Vec<Candidate>)>> {
                let name = matches!(req.mode, Mode::Name | Mode::Hybrid).then(|| {
                    scope.spawn(move || {
                        let t = Instant::now();
                        (names(s, &req.query, allowed, k), elapsed(t))
                    })
                });
                let text_worker = matches!(req.mode, Mode::Text | Mode::Hybrid).then(|| {
                    scope.spawn(move || {
                        let t = Instant::now();
                        text(conn, s, &req.query, allowed, k).map(|r| (r, elapsed(t)))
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
                            Ok((results, embedding, elapsed(t)))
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
                    let (r, e, v) = h
                        .join()
                        .map_err(|_| anyhow::anyhow!("semantic worker panicked"))??;
                    timings.embedding_ms = e;
                    timings.vector_ms = v;
                    branches.push(("semantic", r));
                }
                Ok(branches)
            })?;
            let t = Instant::now();
            let results = fuse(&branches, req.limit)
                .into_iter()
                .map(|(c, m)| hit(s, c, m))
                .collect();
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
    fn non_utf8_hit_has_reversible_json_path_and_bounded_excerpt() {
        let raw = b"/docs/name\xff.txt".to_vec();
        let path = store::from_bytes(raw.clone());
        let snapshot = Snapshot {
            generation: 1,
            files: vec![File {
                id: 1,
                path,
                lower: String::new(),
                ext: "txt".into(),
                body: "a".repeat(10000),
                size: 10000,
                modified: 0,
                hash: String::new(),
                stale: false,
                pages: vec![0, 5000],
            }],
            passages: vec![],
            vectors: vec![],
            ids: HashMap::new(),
        };
        let result = hit(
            &snapshot,
            Candidate {
                file: 0,
                score: 1.,
                passage: None,
                range: Some((0, 10000)),
            },
            vec!["text".into()],
        );
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("path_bytes_hex"));
        assert_eq!(
            result.path_bytes_hex.unwrap(),
            raw.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
        assert_eq!(result.excerpt.unwrap().len(), 2000);
        assert!(result.excerpt_truncated);
        assert_eq!(result.end_byte, Some(10000));
        assert_eq!(result.page, Some(1));
        assert_eq!(result.page_end, Some(2));
    }
}
