//! An index run: walk the chosen folders, publish every name, then prepare what changed
//! and publish it.
//!
//! The walk comes first and is published on its own, so every file is findable by name
//! within seconds, before any is read: new documents get a placeholder row marked
//! [`PENDING`] until their contents are indexed. That first publish also removes files
//! that disappeared, since only after the whole walk is it known what still exists.
//!
//! Preparing (reading, extracting, chunking) happens outside any transaction, so a long
//! run never blocks searches; passages are embedded on worker threads meanwhile
//! ([`Lazy`]). Prepared files are published in batches of about [`BATCH_BYTES`]: each
//! batch is one transaction that bumps the generation and writes the matching
//! `snapshot.bin`, followed by a full-text update. An interrupted run therefore keeps
//! every finished batch, and the next run skips those files by size and modification
//! time.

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
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Prepared changes are published whenever this much is staged, bounding memory on
/// large folders and keeping finished work if a run is interrupted.
const BATCH_BYTES: usize = 256 * 1024 * 1024;
const PROGRESS_EVERY: Duration = Duration::from_millis(100);
/// The hash of a placeholder row: a document found by the walk whose contents are not
/// indexed yet. It never matches a real hash, so the next run prepares it.
pub const PENDING: &str = "pending";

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
    /// Files found by the walk so far.
    pub walked: usize,
    /// Documents (files with contents to read) among them.
    pub documents: usize,
    /// Files whose contents are checked so far: other files during the walk, then
    /// documents.
    pub checked: usize,
    /// New, changed or failed files among them.
    pub changed: usize,
    /// Passages prepared so far.
    pub chunks: usize,
    /// The walk is published: every file is findable by name.
    pub named: bool,
    /// Everything is prepared and the final batch is being written.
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
    index_in_batches(dir, roots, model, progress, BATCH_BYTES)
}

/// [`index`], publishing whenever `batch_bytes` of prepared files are staged.
fn index_in_batches(
    dir: &Path,
    roots: &[PathBuf],
    model: &mut Lazy,
    progress: &mut dyn FnMut(&Status),
    batch_bytes: usize,
) -> Result<IndexReport> {
    let started = Instant::now();
    let identity = model.identity.clone();
    let mut run = Run::open(dir, roots, &identity)?;
    run.batch_bytes = batch_bytes;
    let old = store::paths(&run.conn, "SELECT path FROM files")?;
    let rules = Rules::new(&dir.canonicalize()?, store::excludes(&run.conn)?);
    let mut seen = HashSet::new();
    let mut unreadable = Vec::new();
    // Walked documents, whose contents are prepared after every name is published.
    let mut walked = Vec::new();
    let mut shown = Throttle::default();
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
            shown.call(|| progress(&run.status(false, path.clone())));
            let contents = extract::supported(&path);
            if contents {
                run.name(&path)?;
                walked.push(path);
                run.documents += 1;
            } else {
                run.checked += 1;
                run.visit(path, model)?;
            }
        }
    }
    let gone = Walked {
        old,
        seen: &seen,
        unreadable: &unreadable,
    };
    run.publish(Some(&gone), true)?;
    run.named = true;
    for path in walked {
        run.checked += 1;
        shown.call(|| progress(&run.status(false, path.clone())));
        run.visit(path, model)?;
    }
    run.collect(model, true)?;
    progress(&run.status(true, PathBuf::new()));
    if !run.batch.is_empty() {
        run.publish(None, true)?;
    }
    if run.snapshot_behind {
        snapshot::refresh(dir, &identity)?;
    }
    let mut report = run.finish();
    report.elapsed_ms = crate::elapsed_ms(started);
    Ok(report)
}

/// Calls at most once per [`PROGRESS_EVERY`].
#[derive(Default)]
struct Throttle(Option<Instant>);

impl Throttle {
    fn call(&mut self, f: impl FnOnce()) {
        if self.0.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) {
            f();
            self.0 = Some(Instant::now());
        }
    }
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
    /// New documents, to be findable by name before their contents are prepared.
    named: Vec<(PathBuf, u64, u64)>,
    bytes: usize,
}

impl Batch {
    fn is_empty(&self) -> bool {
        self.pending.is_empty()
            && self.touched.is_empty()
            && self.failed.is_empty()
            && self.named.is_empty()
    }
}

/// A prepared file whose passages are being embedded.
struct Embedding {
    pending: Pending,
    left: usize,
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
    /// Staged bytes that fill a batch.
    batch_bytes: usize,
    /// The last publish left the snapshot to the daemon.
    snapshot_behind: bool,
    /// Documents found by the walk, for progress.
    documents: usize,
    /// Files whose contents are prepared (or need none), for progress.
    checked: usize,
    named: bool,
    /// Prepared files by number, while their passages are embedded.
    embedding: HashMap<u64, Embedding>,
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
            batch_bytes: BATCH_BYTES,
            snapshot_behind: false,
            documents: 0,
            checked: 0,
            named: false,
            embedding: HashMap::new(),
        })
    }

    fn status(&self, saving: bool, path: PathBuf) -> Status {
        let r = &self.report;
        Status {
            walked: r.files_seen,
            documents: self.documents,
            checked: self.checked,
            changed: r.updated + self.batch.pending.len() + self.embedding.len() + r.failures.len(),
            chunks: r.chunks,
            named: self.named,
            saving,
            path,
        }
    }

    /// Stages a placeholder for a document the index has never seen, so its name is
    /// searchable at the end of the walk.
    fn name(&mut self, path: &Path) -> Result<()> {
        let known = self
            .conn
            .prepare_cached("SELECT 1 FROM files WHERE path=?1")?
            .exists([store::path_bytes(path)])?;
        if !known && let Ok(meta) = fs::symlink_metadata(path) {
            let modified = millis(&meta).unwrap_or(0);
            self.batch
                .named
                .push((path.to_owned(), meta.len(), modified));
        }
        Ok(())
    }

    /// Prepares one walked file and stages the result, or queues its passages for
    /// embedding; publishes whenever a batch is full.
    fn visit(&mut self, path: PathBuf, model: &mut Lazy) -> Result<()> {
        match prepare(&self.conn, self.dir, &path, model) {
            Ok(Prepared::Unchanged) => self.report.unchanged += 1,
            Ok(Prepared::Touched(size, modified)) => {
                self.report.unchanged += 1;
                self.batch.touched.push((path, size, modified));
            }
            Ok(Prepared::Changed(pending)) if pending.chunks.is_empty() => self.stage(*pending)?,
            Ok(Prepared::Changed(pending)) => {
                let file = model.number_file();
                for (i, chunk) in pending.chunks.iter().enumerate() {
                    model.submit(file << 32 | i as u64, chunk.embedding_text.clone())?;
                }
                let left = pending.chunks.len();
                let pending = *pending;
                self.embedding.insert(file, Embedding { pending, left });
            }
            Err(e) => self.fail(path, &e),
        }
        self.collect(model, false)
    }

    /// Stages files whose passages are all embedded, waiting for the rest if `wait`.
    fn collect(&mut self, model: &Lazy, wait: bool) -> Result<()> {
        while let Some((number, vector)) = model.finished(wait && !self.embedding.is_empty())? {
            let file = number >> 32;
            let Some(embedding) = self.embedding.get_mut(&file) else {
                continue;
            };
            match vector {
                Ok(vector) => {
                    embedding.pending.vectors[(number & 0xffff_ffff) as usize] = vector;
                    embedding.left -= 1;
                    if embedding.left == 0 {
                        let done = self.embedding.remove(&file).context("embedded file")?;
                        self.stage(done.pending)?;
                    }
                }
                Err(e) => {
                    let failed = self.embedding.remove(&file).context("embedded file")?;
                    self.fail(failed.pending.path, &e);
                }
            }
        }
        Ok(())
    }

    fn stage(&mut self, pending: Pending) -> Result<()> {
        self.report.chunks += pending.chunks.len();
        self.batch.bytes += pending.bytes();
        self.batch.pending.push(pending);
        if self.batch.bytes >= self.batch_bytes {
            self.publish(None, false)?;
        }
        Ok(())
    }

    fn fail(&mut self, path: PathBuf, error: &anyhow::Error) {
        let message = format!("{}: {error:#}", path.display());
        self.report.failures.push(message.clone());
        self.batch.failed.push((path, message));
    }

    /// Writes the staged batch in one transaction and updates the full-text index.
    /// With `walked`, also removes files that disappeared from the roots. With
    /// `snapshot`, also writes the snapshot, so the daemon need not rebuild it; that
    /// costs O(index) under the write lock, so batches in between leave it to the daemon.
    fn publish(&mut self, walked: Option<&Walked>, snapshot: bool) -> Result<()> {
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
        write_named(&tx, &batch.named)?;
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
        // Written before the commit, so a search never finds a generation without its
        // snapshot and rebuilds it inline; `publish_id` makes the key of a transaction
        // that fails to commit unmatchable.
        store::set(&tx, "publish_id", &publish_id())?;
        let after = snapshot::key(&tx, self.identity)?;
        if snapshot {
            snapshot::write_current(self.dir, &tx, self.identity, &after)?;
        }
        tx.commit()?;
        self.snapshot_behind = !snapshot;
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
    let chunks = chunk(model, &body)?;
    let vectors = vec![Vec::new(); chunks.len()];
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

/// What the index holds for a file. A file with a recorded failure, or a placeholder,
/// is never treated as unchanged, so it is retried.
struct Indexed {
    hash: String,
    size: u64,
    modified: u64,
}

fn indexed(conn: &Connection, path: &Path) -> Result<Option<Indexed>> {
    let sql = "SELECT hash, size, modified FROM files
               WHERE path=?1 AND hash != ?2
                 AND NOT EXISTS(SELECT 1 FROM failures WHERE failures.path=files.path)";
    let row = conn
        .prepare_cached(sql)?
        .query_row(params![store::path_bytes(path), PENDING], |r| {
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

/// Splits `body` into passages. The model is loaded on first use, so a run of files
/// without text never loads it.
fn chunk(model: &mut Lazy, body: &Extracted) -> Result<Vec<Chunk>> {
    if body.text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let title: String = body
        .text
        .lines()
        .find(|s| !s.trim().is_empty())
        .unwrap_or("")
        .chars()
        .take(100)
        .collect();
    model.chunker()?.chunk(body, &title)
}

/// Unique to one publish attempt.
fn publish_id() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}-{}", now.as_nanos(), std::process::id())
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

fn write_named(tx: &Transaction, named: &[(PathBuf, u64, u64)]) -> Result<()> {
    for (path, size, modified) in named {
        tx.execute(
            "INSERT OR IGNORE INTO files(path, display_path, ext, hash, size, modified, body, pages)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, '', '[]')",
            params![
                store::path_bytes(path),
                path.to_string_lossy(),
                extract::extension(path),
                PENDING,
                i64::try_from(*size)?,
                i64::try_from(*modified)?
            ],
        )?;
    }
    Ok(())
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
            "UPDATE files SET hash='extraction-failed' WHERE path=?1 AND hash=?2",
            params![store::path_bytes(path), PENDING],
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn a_run_whose_last_batch_filled_up_still_leaves_a_current_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        // Empty text has no passages, so it is staged without the model.
        std::fs::write(home.path().join("blank.txt"), " ").unwrap();
        std::fs::create_dir_all(dir.path().join("model")).unwrap();
        std::fs::write(dir.path().join("model/manifest.json"), "{}").unwrap();
        let mut model = Lazy::new(&dir.path().join("model"), 1).unwrap();
        let roots = [home.path().to_owned()];
        let report = index_in_batches(dir.path(), &roots, &mut model, &mut |_| {}, 0).unwrap();
        assert_eq!((report.updated, report.failures.len()), (1, 0));

        let written = || {
            let meta = fs::metadata(dir.path().join("snapshot.bin")).unwrap();
            (meta.ino(), meta.mtime_nsec())
        };
        let before = written();
        let conn = store::read(dir.path()).unwrap();
        snapshot::Snapshot::open(dir.path(), &conn, &model.identity).unwrap();
        assert_eq!(written(), before, "the search had to rebuild the snapshot");
    }
}
