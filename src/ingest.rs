//! An index run: walk the chosen folders, prepare what changed, publish it.
//!
//! Preparing (reading, extracting, chunking, embedding) happens outside any
//! transaction, so a long run never blocks searches. Prepared files are published in
//! batches of about [`BATCH_BYTES`]: each batch is one transaction that bumps the
//! generation, followed by a full-text update. An interrupted run therefore keeps every
//! finished batch, and the next run skips those files by size and modification time.
//! Files that disappeared are removed only by the final publish, after the whole walk,
//! because only then is it known what still exists.

use crate::{
    chunk::Chunk,
    extract::{self, Extracted, MAX_INPUT},
    fulltext::FullText,
    model::{DIM, Lazy},
    snapshot, store,
    walk::{self, Item, Rules},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Prepared changes are published whenever this much is staged, bounding memory on
/// large folders and keeping finished work if a run is interrupted.
const BATCH_BYTES: usize = 256 * 1024 * 1024;
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// What an index run did, printed as JSON by `rove index` when not on a terminal.
#[derive(Debug, Default, Serialize)]
pub struct IndexReport {
    pub files_seen: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub chunks: usize,
    /// One line per file or folder that could not be read, with the reason.
    pub failures: Vec<String>,
    pub elapsed_ms: f64,
    /// The generation the run published last.
    pub generation: u64,
}

/// Progress of an index run, reported at most every 100 ms and once before saving.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// Files walked so far.
    pub checked: usize,
    /// New, changed or failed files among them.
    pub changed: usize,
    /// Passages prepared so far.
    pub chunks: usize,
    /// The walk is done and the final batch is being written.
    pub saving: bool,
    /// The file being checked.
    pub path: PathBuf,
}

/// Indexes `roots` into the data directory `dir`, loading the model only if some file
/// changed. Returns once everything is published and the search files are refreshed.
pub fn index(
    dir: &Path,
    roots: &[PathBuf],
    model: &mut Lazy,
    progress: &mut dyn FnMut(&Status),
) -> Result<IndexReport> {
    let started = Instant::now();
    let identity = model.identity.clone();
    let mut run = Run::open(dir, roots, &identity)?;
    let old = store::paths(&run.conn, "SELECT path FROM files")?;
    let rules = Rules::new(&dir.canonicalize()?, store::excludes(&run.conn)?);
    let mut seen = HashSet::new();
    let mut unreadable = Vec::new();
    let mut last_shown: Option<Instant> = None;
    for root in run.roots.clone() {
        for item in walk::walk(&root, &rules) {
            let path = match item {
                Item::File(path) => path,
                Item::Unreadable(path, error) => {
                    let failure = format!("{}: cannot read folder: {error}", path.display());
                    run.report.failures.push(failure);
                    unreadable.push(path);
                    continue;
                }
            };
            if !seen.insert(path.clone()) {
                continue;
            }
            run.report.files_seen += 1;
            if last_shown.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) {
                progress(&run.status(false, path.clone()));
                last_shown = Some(Instant::now());
            }
            run.visit(path, model)?;
        }
    }
    progress(&run.status(true, PathBuf::new()));
    run.publish(Some(&Walked {
        old,
        seen: &seen,
        unreadable: &unreadable,
    }))?;
    let mut report = run.finish();
    snapshot::refresh(dir, &identity)?;
    report.elapsed_ms = crate::elapsed_ms(started);
    Ok(report)
}

/// A file ready to publish.
struct Pending {
    path: PathBuf,
    hash: String,
    size: u64,
    modified: u64,
    body: Extracted,
    chunks: Vec<Chunk>,
    vectors: Vec<Vec<f32>>,
}

impl Pending {
    /// Memory held until published.
    fn bytes(&self) -> usize {
        let embedded: usize = self.chunks.iter().map(|c| c.embedding_text.len()).sum();
        self.body.text.len() + self.vectors.len() * DIM * 4 + embedded
    }
}

/// What preparing one file found.
enum Prepared {
    /// Same size and modification time as indexed.
    Unchanged,
    /// Same contents, new size or modification time.
    Touched(u64, u64),
    Changed(Box<Pending>),
}

/// Everything waiting for the next publish.
#[derive(Default)]
struct Batch {
    pending: Vec<Pending>,
    touched: Vec<(PathBuf, u64, u64)>,
    failed: Vec<(PathBuf, String)>,
    bytes: usize,
}

/// After the whole walk: what existed before, and what was seen, to detect removals.
struct Walked<'a> {
    old: Vec<PathBuf>,
    seen: &'a HashSet<PathBuf>,
    /// Folders that could not be read; their indexed files are kept.
    unreadable: &'a [PathBuf],
}

impl Walked<'_> {
    fn gone(&self, roots: &[PathBuf], path: &Path) -> bool {
        roots.iter().any(|r| path.starts_with(r))
            && !self.seen.contains(path)
            && !self.unreadable.iter().any(|u| path.starts_with(u))
    }
}

/// State of one index run.
struct Run<'a> {
    dir: &'a Path,
    conn: Connection,
    identity: &'a str,
    /// The generation this run last saw. Publishing against any other is refused.
    generation: u64,
    roots: Vec<PathBuf>,
    report: IndexReport,
    batch: Batch,
}

impl<'a> Run<'a> {
    /// Opens the index and checks that `roots` can be indexed with this model.
    fn open(dir: &'a Path, roots: &[PathBuf], identity: &'a str) -> Result<Self> {
        ensure!(!roots.is_empty(), "select at least one root");
        let conn = store::open(dir)?;
        if let Some(indexed) = store::get(&conn, "model")? {
            ensure!(
                indexed == identity,
                "model/chunker mismatch: use a fresh data directory and reindex all roots"
            );
        }
        let data = dir.canonicalize()?;
        let roots = roots
            .iter()
            .map(|p| {
                let root = p
                    .canonicalize()
                    .with_context(|| format!("cannot access root {}", p.display()))?;
                ensure!(
                    root.is_dir(),
                    "root must be a directory: {}",
                    root.display()
                );
                ensure!(root != data, "cannot index the data directory itself");
                Ok(root)
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            dir,
            generation: store::generation(&conn)?,
            conn,
            identity,
            roots,
            report: IndexReport::default(),
            batch: Batch::default(),
        })
    }

    fn status(&self, saving: bool, path: PathBuf) -> Status {
        let r = &self.report;
        Status {
            checked: r.files_seen,
            changed: r.updated + self.batch.pending.len() + r.failures.len(),
            chunks: r.chunks,
            saving,
            path,
        }
    }

    /// Prepares one walked file and stages the result, publishing a full batch.
    fn visit(&mut self, path: PathBuf, model: &mut Lazy) -> Result<()> {
        match prepare(&self.conn, self.dir, &path, model) {
            Ok(Prepared::Unchanged) => self.report.unchanged += 1,
            Ok(Prepared::Touched(size, modified)) => {
                self.report.unchanged += 1;
                self.batch.touched.push((path, size, modified));
            }
            Ok(Prepared::Changed(pending)) => {
                self.report.chunks += pending.chunks.len();
                self.batch.bytes += pending.bytes();
                self.batch.pending.push(*pending);
                if self.batch.bytes >= BATCH_BYTES {
                    self.publish(None)?;
                }
            }
            Err(e) => {
                let message = format!("{}: {e:#}", path.display());
                self.report.failures.push(message.clone());
                self.batch.failed.push((path, message));
            }
        }
        Ok(())
    }

    /// Writes the staged batch in one transaction and updates the full-text index.
    /// With `walked`, also removes files that disappeared from the roots.
    fn publish(&mut self, walked: Option<&Walked>) -> Result<()> {
        let batch = std::mem::take(&mut self.batch);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Another indexer may have published since this one started preparing; its
        // changes would be overwritten by work prepared against an older index.
        ensure!(
            store::generation(&tx)? == self.generation,
            "index changed during preparation; retry indexing"
        );
        let before = snapshot::key(&tx, self.identity)?;
        let updated = write_pending(&tx, batch.pending)?;
        write_touched(&tx, &batch.touched)?;
        write_failed(&tx, &batch.failed)?;
        let removed = match walked {
            Some(walked) => remove_gone(&tx, &self.roots, walked)?,
            None => Vec::new(),
        };
        write_roots(&tx, &self.roots)?;
        self.generation += 1;
        store::set(&tx, "model", self.identity)?;
        store::set(&tx, "generation", &self.generation.to_string())?;
        let after = snapshot::key(&tx, self.identity)?;
        tx.commit()?;
        self.report.updated += updated.len();
        self.report.removed += removed.len();
        self.report.generation = self.generation;
        FullText::open_or_create(self.dir)?.apply(
            &store::read(self.dir)?,
            &before,
            &after,
            &updated,
            &removed,
        )
    }

    fn finish(self) -> IndexReport {
        self.report
    }
}

/// Decides whether `path` changed since it was indexed and, if so, reads, extracts,
/// chunks and embeds it. Unsupported formats are recorded by name with empty text.
fn prepare(conn: &Connection, dir: &Path, path: &Path, model: &mut Lazy) -> Result<Prepared> {
    let supported = extract::supported(path);
    let meta = if supported {
        extract::local_metadata(path)?
    } else {
        fs::symlink_metadata(path)?
    };
    ensure!(!meta.file_type().is_symlink(), "file became a symlink");
    let (size, modified) = (meta.len(), millis(&meta)?);
    let prior = indexed(conn, path)?;
    if let Some(p) = &prior
        && p.size == size
        && p.modified == modified
    {
        return Ok(Prepared::Unchanged);
    }
    let bytes = if supported {
        ensure!(size <= MAX_INPUT, "input exceeds 20 MiB");
        Some(fs::read(path)?)
    } else {
        None
    };
    let hash = match &bytes {
        Some(b) => blake3::hash(b).to_hex().to_string(),
        None => format!("metadata:{size}:{modified}"),
    };
    if prior.is_some_and(|p| p.hash == hash) {
        return Ok(Prepared::Touched(size, modified));
    }
    let body = match bytes {
        Some(b) if extract::plain(path) => extract::plain_text(b)?,
        Some(_) => {
            let body = extract::extract_bounded(path, dir)?;
            let after = extract::local_metadata(path)?;
            ensure!(
                after.len() == size && millis(&after)? == modified,
                "file changed during extraction; retry indexing"
            );
            body
        }
        None => Extracted::default(),
    };
    let (chunks, vectors) = embed(model, &body)?;
    Ok(Prepared::Changed(Box::new(Pending {
        path: path.to_owned(),
        hash,
        size,
        modified,
        body,
        chunks,
        vectors,
    })))
}

/// What the index holds for a file. A file with a recorded failure is never treated
/// as unchanged, so it is retried.
struct Indexed {
    hash: String,
    size: u64,
    modified: u64,
}

fn indexed(conn: &Connection, path: &Path) -> Result<Option<Indexed>> {
    let sql = "SELECT hash, size, modified FROM files
               WHERE path=?1 AND NOT EXISTS(SELECT 1 FROM failures WHERE failures.path=files.path)";
    let row = conn
        .prepare_cached(sql)?
        .query_row([store::path_bytes(path)], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .optional()?;
    row.map(|(hash, size, modified)| {
        Ok(Indexed {
            hash,
            size: u64::try_from(size)?,
            modified: u64::try_from(modified)?,
        })
    })
    .transpose()
}

/// Splits `body` into passages and embeds them. The model is loaded on first use, so
/// a run of files without text never loads it.
fn embed(model: &mut Lazy, body: &Extracted) -> Result<(Vec<Chunk>, Vec<Vec<f32>>)> {
    if body.text.trim().is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let title: String = body
        .text
        .lines()
        .find(|s| !s.trim().is_empty())
        .unwrap_or("")
        .chars()
        .take(100)
        .collect();
    let model = model.get()?;
    let chunks = model.chunker.chunk(body, &title)?;
    if chunks.is_empty() {
        return Ok((chunks, Vec::new()));
    }
    let texts: Vec<_> = chunks.iter().map(|c| c.embedding_text.clone()).collect();
    let vectors = model.documents(&texts)?;
    ensure!(
        vectors.len() == chunks.len() && vectors.iter().all(|v| v.len() == DIM),
        "embedding count mismatch"
    );
    Ok((chunks, vectors))
}

fn millis(meta: &fs::Metadata) -> Result<u64> {
    Ok(u64::try_from(
        meta.modified()?.duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

/// Upserts each file and replaces its passages. Returns (row id, text) for the
/// full-text index.
fn write_pending(tx: &Transaction, pending: Vec<Pending>) -> Result<Vec<(i64, String)>> {
    let mut updated = Vec::new();
    for p in pending {
        let id: i64 = tx.query_row(
            "INSERT INTO files(path, display_path, ext, hash, size, modified, body, pages)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(path) DO UPDATE SET
                display_path=excluded.display_path, ext=excluded.ext, hash=excluded.hash,
                size=excluded.size, modified=excluded.modified, body=excluded.body,
                pages=excluded.pages
             RETURNING id",
            params![
                store::path_bytes(&p.path),
                p.path.to_string_lossy(),
                extract::extension(&p.path),
                p.hash,
                i64::try_from(p.size)?,
                i64::try_from(p.modified)?,
                p.body.text,
                serde_json::to_string(&p.body.pages)?
            ],
            |r| r.get(0),
        )?;
        tx.execute("DELETE FROM chunks WHERE file_id=?1", [id])?;
        let mut insert = tx.prepare_cached(
            "INSERT INTO chunks(file_id, start, end, page, page_end, vector)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for (c, v) in p.chunks.iter().zip(&p.vectors) {
            insert.execute(params![
                id,
                i64::try_from(c.start)?,
                i64::try_from(c.end)?,
                c.page,
                c.page_end,
                store::vector_bytes(v)
            ])?;
        }
        tx.execute(
            "DELETE FROM failures WHERE path=?1",
            [store::path_bytes(&p.path)],
        )?;
        updated.push((id, p.body.text));
    }
    Ok(updated)
}

fn write_touched(tx: &Transaction, touched: &[(PathBuf, u64, u64)]) -> Result<()> {
    for (path, size, modified) in touched {
        tx.execute(
            "UPDATE files SET size=?2, modified=?3 WHERE path=?1",
            params![
                store::path_bytes(path),
                i64::try_from(*size)?,
                i64::try_from(*modified)?
            ],
        )?;
    }
    Ok(())
}

/// Records failures. A new file that failed still gets a row, so it is found by name.
fn write_failed(tx: &Transaction, failed: &[(PathBuf, String)]) -> Result<()> {
    for (path, error) in failed {
        let meta = fs::symlink_metadata(path).ok();
        let size = meta.as_ref().map_or(0, fs::Metadata::len);
        let modified = meta.and_then(|m| millis(&m).ok()).unwrap_or(0);
        tx.execute(
            "INSERT OR IGNORE INTO files(path, display_path, ext, hash, size, modified, body, pages)
             VALUES(?1, ?2, ?3, 'extraction-failed', ?4, ?5, '', '[]')",
            params![
                store::path_bytes(path),
                path.to_string_lossy(),
                extract::extension(path),
                i64::try_from(size)?,
                i64::try_from(modified)?
            ],
        )?;
        tx.execute(
            "INSERT INTO failures VALUES(?1, ?2)
             ON CONFLICT(path) DO UPDATE SET error=excluded.error",
            params![store::path_bytes(path), error],
        )?;
    }
    Ok(())
}

/// Removes files under `roots` that the walk did not see. Returns their row ids.
fn remove_gone(tx: &Transaction, roots: &[PathBuf], walked: &Walked) -> Result<Vec<i64>> {
    let mut removed = Vec::new();
    for path in walked.old.iter().filter(|p| walked.gone(roots, p)) {
        removed.extend(store::remove_file(tx, path)?);
    }
    // Failures for files that never got a row (or whose row is already gone).
    for path in store::paths(tx, "SELECT path FROM failures")? {
        if walked.gone(roots, &path) {
            tx.execute(
                "DELETE FROM failures WHERE path=?1",
                [store::path_bytes(&path)],
            )?;
        }
    }
    Ok(removed)
}

fn write_roots(tx: &Transaction, roots: &[PathBuf]) -> Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    for root in roots {
        tx.execute(
            "INSERT INTO roots VALUES(?1, ?2)
             ON CONFLICT(path) DO UPDATE SET indexed_at=excluded.indexed_at",
            params![store::path_bytes(root), i64::try_from(now)?],
        )?;
    }
    Ok(())
}

/// Stops searching `removed` roots: deletes their files from the index, except files
/// that are also inside a root that stays. Returns the number of files removed.
pub fn remove_roots(dir: &Path, removed: &[PathBuf], identity: &str) -> Result<usize> {
    let mut conn = store::open(dir)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let before = snapshot::key(&tx, identity)?;
    let roots = store::paths(&tx, "SELECT path FROM roots")?;
    let kept: Vec<&PathBuf> = roots.iter().filter(|r| !removed.contains(r)).collect();
    let gone = |path: &Path| {
        removed.iter().any(|r| path.starts_with(r)) && !kept.iter().any(|r| path.starts_with(r))
    };
    let mut ids = Vec::new();
    for path in store::paths(&tx, "SELECT path FROM files")? {
        if gone(&path) {
            ids.extend(store::remove_file(&tx, &path)?);
        }
    }
    for root in removed {
        tx.execute("DELETE FROM roots WHERE path=?1", [store::path_bytes(root)])?;
    }
    store::set(
        &tx,
        "generation",
        &(store::generation(&tx)? + 1).to_string(),
    )?;
    let after = snapshot::key(&tx, identity)?;
    tx.commit()?;
    drop(conn);
    FullText::open_or_create(dir)?.apply(&store::read(dir)?, &before, &after, &[], &ids)?;
    snapshot::refresh(dir, identity)?;
    Ok(ids.len())
}
