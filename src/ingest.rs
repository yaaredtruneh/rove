use crate::{
    model::{DIM, Lazy},
    store,
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const MAX_INPUT: u64 = 20 * 1024 * 1024;
pub const MAX_TEXT: usize = 8 * 1024 * 1024;
#[derive(Debug, Serialize, Deserialize)]
pub struct Extracted {
    pub text: String,
    pub pages: Vec<usize>,
}
#[derive(Debug)]
pub struct Chunk {
    pub start: usize,
    pub end: usize,
    pub page: Option<u32>,
    pub page_end: Option<u32>,
    pub embedding_text: String,
}
pub fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}
pub fn supported(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "txt" | "md" | "markdown" | "py" | "rst" | "c" | "h" | "pdf" | "docx"
    )
}
fn local_metadata(path: &Path) -> Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.file_type().is_file(),
        "content extraction requires a regular local file"
    );
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        // SF_DATALESS, defined by Apple's sys/stat.h: reading can materialize
        // cloud-only content through the OS. Keep the filename, defer its contents.
        ensure!(
            meta.st_flags() & 0x4000_0000 == 0,
            "content is a macOS dataless placeholder; download it explicitly and reindex"
        );
    }
    Ok(meta)
}

/// Formats decoded directly from their bytes; parsers for the rest run in a subprocess.
pub fn plain(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "txt" | "md" | "markdown" | "py" | "rst" | "c" | "h"
    )
}
pub fn plain_text(bytes: Vec<u8>) -> Result<Extracted> {
    let text = String::from_utf8(bytes).context("text is not valid UTF-8")?;
    ensure!(text.len() <= MAX_TEXT, "extracted text exceeds 8 MiB");
    ensure!(!text.trim().is_empty(), "no extractable text");
    Ok(Extracted {
        text,
        pages: Vec::new(),
    })
}
pub fn extract(path: &Path) -> Result<Extracted> {
    ensure!(
        local_metadata(path)?.len() <= MAX_INPUT,
        "input exceeds 20 MiB extraction limit"
    );
    if plain(path) {
        return plain_text(fs::read(path)?);
    }
    let mut pages = Vec::new();
    let text = match extension(path).as_str() {
        "pdf" => {
            let extracted =
                pdf_extract::extract_text_by_pages(path).context("PDF text extraction failed")?;
            ensure!(extracted.len() <= 2000, "PDF exceeds 2000-page limit");
            let mut body = String::new();
            for page in extracted {
                pages.push(body.len());
                body.push_str(&page);
                body.push_str("\n\n");
                ensure!(body.len() <= MAX_TEXT, "extracted PDF exceeds 8 MiB");
            }
            body
        }
        "docx" => {
            let file = fs::File::open(path)?;
            let mut zip = zip::ZipArchive::new(file)?;
            let mut entry = zip
                .by_name("word/document.xml")
                .context("DOCX has no document.xml")?;
            ensure!(entry.size() <= MAX_TEXT as u64, "DOCX XML exceeds 8 MiB");
            let mut xml = String::new();
            entry
                .by_ref()
                .take(MAX_TEXT as u64 + 1)
                .read_to_string(&mut xml)?;
            ensure!(xml.len() <= MAX_TEXT, "DOCX XML exceeds 8 MiB");
            docx_text(&xml)?
        }
        _ => bail!("unsupported extraction format"),
    };
    ensure!(text.len() <= MAX_TEXT, "extracted text exceeds 8 MiB");
    ensure!(
        !text.trim().is_empty(),
        "no extractable text (scanned PDFs require OCR, which is unsupported)"
    );
    Ok(Extracted { text, pages })
}
pub fn docx_text(xml: &str) -> Result<String> {
    use quick_xml::{Reader, events::Event};
    let mut reader = Reader::from_str(xml);
    let mut output = String::new();
    let mut in_text = false;
    loop {
        match reader.read_event()? {
            Event::Start(e) if e.local_name().as_ref() == b"t" => in_text = true,
            Event::End(e) if e.local_name().as_ref() == b"t" => in_text = false,
            Event::End(e) if e.local_name().as_ref() == b"p" => output.push_str("\n\n"),
            Event::End(e) if e.local_name().as_ref() == b"tc" => output.push('\t'),
            Event::Empty(e) if e.local_name().as_ref() == b"tab" => output.push('\t'),
            Event::Empty(e) if matches!(e.local_name().as_ref(), b"br" | b"cr") => {
                output.push('\n')
            }
            Event::Text(e) if in_text => output.push_str(&e.decode()?),
            Event::CData(e) if in_text => output.push_str(&e.decode()?),
            Event::GeneralRef(e) if in_text => {
                let name = e.decode()?;
                if let Some(c) = e.resolve_char_ref()? {
                    output.push(c);
                } else if let Some(value) = quick_xml::escape::resolve_predefined_entity(&name) {
                    output.push_str(value);
                } else {
                    bail!("unsupported XML entity {name}");
                }
            }
            Event::Eof => break,
            _ => {}
        }
        ensure!(output.len() <= MAX_TEXT, "DOCX text exceeds 8 MiB");
    }
    Ok(output)
}
// The child process makes the extraction deadline enforceable even if a parser hangs.
pub fn extract_bounded(path: &Path, dir: &Path) -> Result<Extracted> {
    let target = tempfile::NamedTempFile::new_in(dir)?;
    let errors = tempfile::NamedTempFile::new_in(dir)?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg("__extract")
        .arg(path)
        .arg(target.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(errors.reopen()?)
        .spawn()?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                let mut message = String::new();
                errors.reopen()?.take(4096).read_to_string(&mut message)?;
                bail!("extraction failed: {}", message.trim());
            }
            break;
        }
        if start.elapsed() > Duration::from_secs(10) {
            child.kill()?;
            child.wait()?;
            bail!("extraction exceeded 10-second limit");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    ensure!(
        target.as_file().metadata()?.len() <= MAX_TEXT as u64 * 2,
        "extraction output too large"
    );
    Ok(serde_json::from_reader(target.reopen()?)?)
}
fn tokens(source: &tokenizers::Tokenizer, text: &str) -> Result<Vec<(usize, usize)>> {
    let mut tokenizer = source.clone();
    tokenizer
        .with_truncation(None)
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    Ok(tokenizer
        .encode(text, false)
        .map_err(|e| anyhow::anyhow!(e.to_string()))?
        .get_offsets()
        .to_vec())
}
pub fn chunk(
    tokenizer: &tokenizers::Tokenizer,
    extracted: &Extracted,
    title: &str,
) -> Result<Vec<Chunk>> {
    let text = &extracted.text;
    let offsets = tokens(tokenizer, text)?;
    if offsets.is_empty() {
        return Ok(Vec::new());
    }
    let title = title.chars().take(100).collect::<String>();
    let mut result = Vec::new();
    let mut first = 0;
    while first < offsets.len() {
        let start = offsets[first].0;
        let mut hard = (first + 300).min(offsets.len());
        let section_boundary = text[start..]
            .match_indices("\n#")
            .map(|(i, _)| start + i + 1)
            .find(|&p| p > start)
            .map(|p| offsets.partition_point(|&(a, _)| a < p))
            .filter(|&i| i > first && i < hard);
        if let Some(i) = section_boundary {
            hard = i;
        }
        let mut last = hard;
        // Prefer the latest paragraph or sentence ending within the latter half of the window.
        if hard < offsets.len() {
            for i in (first + 150..hard).rev() {
                let boundary = offsets[i].1;
                let tail = &text[boundary..];
                let current = &text[offsets[i].0..boundary];
                if tail.starts_with("\n\n")
                    || current.ends_with(['.', '!', '?'])
                    || tail.starts_with("\n#")
                {
                    last = i + 1;
                    break;
                }
            }
        }
        let end = offsets[last - 1].1;
        let heading = text[start..end]
            .lines()
            .next()
            .filter(|line| line.starts_with('#'))
            .or_else(|| {
                text[..start]
                    .lines()
                    .rev()
                    .find(|line| line.starts_with('#'))
            })
            .unwrap_or("");
        let heading = heading.chars().take(160).collect::<String>();
        let raw_context = format!("Document: {title}\n{heading}\n");
        let context_tokens = tokens(tokenizer, &raw_context)?;
        let context_end = context_tokens.get(63).map_or(raw_context.len(), |p| p.1);
        let context = &raw_context[..context_end];
        let embedding_text = format!("{context}{}", &text[start..end]);
        ensure!(
            tokens(tokenizer, &embedding_text)?.len() + 2 <= 512,
            "chunk context exceeds model window"
        );
        let page = (!extracted.pages.is_empty())
            .then(|| extracted.pages.partition_point(|&p| p <= start) as u32);
        let page_end = (!extracted.pages.is_empty())
            .then(|| extracted.pages.partition_point(|&p| p < end) as u32);
        result.push(Chunk {
            start,
            end,
            page,
            page_end,
            embedding_text,
        });
        if last == offsets.len() {
            break;
        }
        first = if section_boundary == Some(last) {
            last
        } else {
            last.saturating_sub(40).max(first + 1)
        };
    }
    Ok(result)
}
#[derive(Debug, Default, Serialize)]
pub struct IndexReport {
    pub files_seen: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub chunks: usize,
    pub failures: Vec<String>,
    pub elapsed_ms: f64,
    pub generation: u64,
}
/// Progress of an index run, reported at most every 100 ms and once before saving.
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub checked: usize,
    pub changed: usize,
    pub chunks: usize,
    pub saving: bool,
    pub path: PathBuf,
}

struct Throttle<'a> {
    report: &'a mut dyn FnMut(&Status),
    last: Option<Instant>,
}
impl Throttle<'_> {
    fn show(&mut self, status: impl FnOnce() -> Status) {
        if self
            .last
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(100))
        {
            (self.report)(&status());
            self.last = Some(Instant::now());
        }
    }
}

struct Pending {
    path: PathBuf,
    hash: String,
    size: u64,
    modified: u64,
    body: Extracted,
    chunks: Vec<Chunk>,
    vectors: Vec<Vec<f32>>,
}

/// Prepared changes are published whenever this much is staged, bounding memory on
/// large folders and keeping finished work if a run is interrupted.
const BATCH_BYTES: usize = 256 * 1024 * 1024;

#[derive(Default)]
struct Batch {
    pending: Vec<Pending>,
    touched: Vec<(PathBuf, u64, u64)>,
    failed: Vec<(PathBuf, String)>,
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

pub fn index(
    dir: &Path,
    roots: &[PathBuf],
    model: &mut Lazy,
    progress: &mut dyn FnMut(&Status),
) -> Result<IndexReport> {
    ensure!(!roots.is_empty(), "select at least one root");
    let started = Instant::now();
    let mut progress = Throttle {
        report: progress,
        last: None,
    };
    let mut conn = store::open(dir)?;
    let mut report = IndexReport::default();
    let expected_generation = store::get(&conn, "generation")?.context("missing generation")?;
    if let Some(identity) = store::get(&conn, "model")? {
        ensure!(
            identity == model.identity,
            "model/chunker mismatch: use a fresh data directory and reindex all roots"
        );
    }
    let roots: Vec<_> = roots
        .iter()
        .map(|p| {
            p.canonicalize()
                .with_context(|| format!("cannot access root {}", p.display()))
        })
        .collect::<Result<_>>()?;
    let data = dir.canonicalize()?;
    for root in &roots {
        ensure!(
            root.is_dir(),
            "root must be a directory: {}",
            root.display()
        );
        ensure!(
            !data.starts_with(root) || data != *root,
            "cannot index the data directory itself"
        );
    }
    // Compute changes outside transactions. Inference never blocks readers or a writer lock.
    let mut staged_bytes = 0usize;
    let mut batch = Batch::default();
    let mut expected_generation = expected_generation;
    let mut seen = HashSet::new();
    let mut old = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT path FROM files")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            old.push(store::from_bytes(row.get(0)?));
        }
    }
    let rules = crate::walk::Rules::new(&data, store::excludes(&conn)?);
    let mut unreadable = Vec::new();
    for root in &roots {
        for item in crate::walk::walk(root, &rules) {
            let path = match item {
                crate::walk::Item::File(path) => path,
                crate::walk::Item::Unreadable(path, error) => {
                    report
                        .failures
                        .push(format!("{}: cannot read folder: {error}", path.display()));
                    unreadable.push(path);
                    continue;
                }
            };
            if !seen.insert(path.clone()) {
                continue;
            }
            report.files_seen += 1;
            progress.show(|| Status {
                checked: report.files_seen,
                changed: report.updated + batch.pending.len() + report.failures.len(),
                chunks: report.chunks,
                saving: false,
                path: path.clone(),
            });
            let prepare = (|| -> Result<Option<Pending>> {
                let meta = if supported(&path) {
                    local_metadata(&path)?
                } else {
                    fs::symlink_metadata(&path)?
                };
                ensure!(!meta.file_type().is_symlink(), "file became a symlink");
                let size = meta.len();
                let modified = meta.modified()?.duration_since(UNIX_EPOCH)?.as_millis() as u64;
                let is_supported = supported(&path);
                let prior: Option<(String, i64, i64, bool)> = conn
                    .prepare_cached("SELECT hash,size,modified,EXISTS(SELECT 1 FROM failures WHERE failures.path=files.path) FROM files WHERE path=?1")?
                    .query_row([store::path_bytes(&path)], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                    })
                    .optional()?;
                // Same size and modification time: trust it without reading the file.
                if let Some((_, s, m, false)) = &prior
                    && *s == i64::try_from(size)?
                    && *m == i64::try_from(modified)?
                {
                    return Ok(None);
                }
                // Unsupported files remain discoverable by indexed filename without reading content.
                let bytes = if is_supported {
                    ensure!(size <= MAX_INPUT, "input exceeds 20 MiB");
                    Some(fs::read(&path)?)
                } else {
                    None
                };
                let hash = match &bytes {
                    Some(b) => blake3::hash(b).to_hex().to_string(),
                    None => format!("metadata:{size}:{modified}"),
                };
                if let Some((h, _, _, false)) = &prior
                    && *h == hash
                {
                    batch.touched.push((path.clone(), size, modified));
                    return Ok(None);
                }
                let body = match bytes {
                    Some(b) if plain(&path) => plain_text(b)?,
                    Some(_) => {
                        let body = extract_bounded(&path, dir)?;
                        let after = local_metadata(&path)?;
                        ensure!(
                            after.len() == size
                                && after.modified()?.duration_since(UNIX_EPOCH)?.as_millis() as u64
                                    == modified,
                            "file changed during extraction; retry indexing"
                        );
                        body
                    }
                    None => Extracted {
                        text: String::new(),
                        pages: Vec::new(),
                    },
                };
                let title = body
                    .text
                    .lines()
                    .find(|s| !s.trim().is_empty())
                    .unwrap_or("")
                    .chars()
                    .take(100)
                    .collect::<String>();
                let model = model.get()?;
                let chunks = chunk(&model.inner.tokenizer, &body, &title)?;
                let texts: Vec<_> = chunks.iter().map(|c| c.embedding_text.clone()).collect();
                let vectors = if texts.is_empty() {
                    Vec::new()
                } else {
                    model.documents(&texts)?
                };
                ensure!(
                    vectors.len() == chunks.len() && vectors.iter().all(|v| v.len() == DIM),
                    "embedding count mismatch"
                );
                Ok(Some(Pending {
                    path: path.clone(),
                    hash,
                    size,
                    modified,
                    body,
                    chunks,
                    vectors,
                }))
            })();
            match prepare {
                Ok(Some(p)) => {
                    report.chunks += p.chunks.len();
                    staged_bytes += p.body.text.len()
                        + p.vectors.len() * DIM * 4
                        + p.chunks
                            .iter()
                            .map(|c| c.embedding_text.len())
                            .sum::<usize>();
                    batch.pending.push(p);
                    if staged_bytes >= BATCH_BYTES {
                        publish(
                            dir,
                            &mut conn,
                            &model.identity,
                            &mut expected_generation,
                            &roots,
                            std::mem::take(&mut batch),
                            None,
                            &mut report,
                        )?;
                        staged_bytes = 0;
                    }
                }
                Ok(None) => report.unchanged += 1,
                Err(e) => {
                    let message = format!("{}: {e:#}", path.display());
                    report.failures.push(message.clone());
                    batch.failed.push((path, message));
                }
            }
        }
    }
    (progress.report)(&Status {
        checked: report.files_seen,
        changed: report.updated + batch.pending.len() + report.failures.len(),
        chunks: report.chunks,
        saving: true,
        path: PathBuf::new(),
    });
    publish(
        dir,
        &mut conn,
        &model.identity,
        &mut expected_generation,
        &roots,
        batch,
        Some(Walked {
            old,
            seen: &seen,
            unreadable: &unreadable,
        }),
        &mut report,
    )?;
    drop(conn);
    crate::snapshot::refresh(dir, &model.identity)?;
    report.elapsed_ms = crate::bench::elapsed(started);
    Ok(report)
}

/// Writes one batch in a transaction and updates the full-text index. With `walked`,
/// also removes files that disappeared from the roots.
#[allow(clippy::too_many_arguments)]
fn publish(
    dir: &Path,
    conn: &mut rusqlite::Connection,
    identity: &str,
    expected_generation: &mut String,
    roots: &[PathBuf],
    batch: Batch,
    walked: Option<Walked>,
    report: &mut IndexReport,
) -> Result<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // Concurrent indexers could have prepared against different snapshots. Reject instead
    // of publishing changes against a generation they did not observe.
    let current_generation = store::get(&tx, "generation")?.context("missing generation")?;
    ensure!(
        current_generation == *expected_generation,
        "index changed during preparation; retry indexing"
    );
    let generation = current_generation.parse::<u64>()?;
    let before = crate::snapshot::key(&tx, identity)?;
    let mut updated = Vec::new();
    let mut removed = Vec::new();
    for p in batch.pending {
        tx.execute("INSERT INTO files(path,display_path,ext,hash,size,modified,body,pages) VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(path) DO UPDATE SET display_path=excluded.display_path,ext=excluded.ext,hash=excluded.hash,size=excluded.size,modified=excluded.modified,body=excluded.body,pages=excluded.pages",params![store::path_bytes(&p.path),p.path.to_string_lossy(),extension(&p.path),p.hash,i64::try_from(p.size)?,i64::try_from(p.modified)?,p.body.text,serde_json::to_string(&p.body.pages)?])?;
        let id: i64 = tx.query_row(
            "SELECT id FROM files WHERE path=?1",
            [store::path_bytes(&p.path)],
            |r| r.get(0),
        )?;
        tx.execute("DELETE FROM chunks WHERE file_id=?1", [id])?;
        for (c, v) in p.chunks.into_iter().zip(p.vectors) {
            tx.execute("INSERT INTO chunks(file_id,start,end,page,page_end,vector) VALUES(?1,?2,?3,?4,?5,?6)",params![id,c.start as i64,c.end as i64,c.page,c.page_end,store::vector_bytes(&v)])?;
        }
        tx.execute(
            "DELETE FROM failures WHERE path=?1",
            [store::path_bytes(&p.path)],
        )?;
        updated.push((id, p.body.text));
        report.updated += 1;
    }
    for (path, size, modified) in batch.touched {
        tx.execute(
            "UPDATE files SET size=?2,modified=?3 WHERE path=?1",
            params![
                store::path_bytes(&path),
                i64::try_from(size)?,
                i64::try_from(modified)?
            ],
        )?;
    }
    for (path, error) in batch.failed {
        let meta = fs::symlink_metadata(&path).ok();
        let size = meta.as_ref().map_or(0, |m| m.len());
        let modified = meta
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |t| t.as_millis() as u64);
        tx.execute("INSERT OR IGNORE INTO files(path,display_path,ext,hash,size,modified,body,pages) VALUES(?1,?2,?3,'extraction-failed',?4,?5,'','[]')",params![store::path_bytes(&path),path.to_string_lossy(),extension(&path),i64::try_from(size)?,i64::try_from(modified)?])?;
        tx.execute("INSERT INTO failures VALUES(?1,?2) ON CONFLICT(path) DO UPDATE SET error=excluded.error",params![store::path_bytes(&path),error])?;
    }
    if let Some(walked) = walked {
        for path in &walked.old {
            if walked.gone(roots, path) {
                let id: Option<i64> = tx
                    .query_row(
                        "SELECT id FROM files WHERE path=?1",
                        [store::path_bytes(path)],
                        |r| r.get(0),
                    )
                    .optional()?;
                removed.extend(id);
                tx.execute("DELETE FROM files WHERE path=?1", [store::path_bytes(path)])?;
                tx.execute(
                    "DELETE FROM failures WHERE path=?1",
                    [store::path_bytes(path)],
                )?;
                report.removed += 1;
            }
        }
        // Remove failed-new-file records when those files are subsequently removed as well.
        let failures: Vec<Vec<u8>> = {
            let mut stmt = tx.prepare("SELECT path FROM failures")?;
            stmt.query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        for bytes in failures {
            let path = store::from_bytes(bytes.clone());
            if walked.gone(roots, &path) {
                tx.execute("DELETE FROM failures WHERE path=?1", [bytes])?;
            }
        }
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    for root in roots {
        tx.execute("INSERT INTO roots VALUES(?1,?2) ON CONFLICT(path) DO UPDATE SET indexed_at=excluded.indexed_at",params![store::path_bytes(root),i64::try_from(now)?])?;
    }
    report.generation = generation + 1;
    store::set(&tx, "model", identity)?;
    store::set(&tx, "generation", &report.generation.to_string())?;
    let after = crate::snapshot::key(&tx, identity)?;
    tx.commit()?;
    *expected_generation = report.generation.to_string();
    let reader = store::read(dir)?;
    crate::fulltext::FullText::open_or_create(dir)?
        .apply(&reader, &before, &after, &updated, &removed)?;
    Ok(())
}

/// Stops searching `removed` roots: deletes their files from the index, except files
/// that are also inside a root that stays. Returns the number of files removed.
pub fn remove_roots(dir: &Path, removed: &[PathBuf], identity: &str) -> Result<usize> {
    let mut conn = store::open(dir)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let before = crate::snapshot::key(&tx, identity)?;
    let roots: Vec<PathBuf> = {
        let mut stmt = tx.prepare("SELECT path FROM roots")?;
        stmt.query_map([], |r| r.get::<_, Vec<u8>>(0))?
            .map(|r| r.map(store::from_bytes))
            .collect::<rusqlite::Result<_>>()?
    };
    let kept: Vec<&PathBuf> = roots.iter().filter(|r| !removed.contains(r)).collect();
    let gone = |path: &Path| {
        removed.iter().any(|r| path.starts_with(r)) && !kept.iter().any(|r| path.starts_with(r))
    };
    let files: Vec<(i64, PathBuf)> = {
        let mut stmt = tx.prepare("SELECT id,path FROM files")?;
        stmt.query_map([], |r| Ok((r.get(0)?, store::from_bytes(r.get(1)?))))?
            .collect::<rusqlite::Result<_>>()?
    };
    let mut ids = Vec::new();
    for (id, path) in files.iter().filter(|(_, p)| gone(p)) {
        tx.execute("DELETE FROM files WHERE id=?1", [id])?;
        tx.execute(
            "DELETE FROM failures WHERE path=?1",
            [store::path_bytes(path)],
        )?;
        ids.push(*id);
    }
    for root in removed {
        tx.execute("DELETE FROM roots WHERE path=?1", [store::path_bytes(root)])?;
    }
    let generation: u64 = store::get(&tx, "generation")?
        .context("missing generation")?
        .parse()?;
    store::set(&tx, "generation", &(generation + 1).to_string())?;
    let after = crate::snapshot::key(&tx, identity)?;
    tx.commit()?;
    drop(conn);
    crate::fulltext::FullText::open_or_create(dir)?.apply(
        &store::read(dir)?,
        &before,
        &after,
        &[],
        &ids,
    )?;
    crate::snapshot::refresh(dir, identity)?;
    Ok(ids.len())
}
