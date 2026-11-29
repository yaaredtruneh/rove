//! The in-memory view of one index generation, and its on-disk cache.
//!
//! SQLite is the source of truth. `snapshot.bin` is derived from it: file metadata,
//! chunk offsets, and vectors for one generation, laid out so the daemon can map the
//! vectors instead of copying them onto its heap. A key built from the database
//! identifies the generation it was derived from; a mismatch means "rebuild".

#![allow(
    unsafe_code,
    reason = "mapping the file and viewing its bytes as vectors; each has a SAFETY comment"
)]

use crate::{
    model::DIM,
    names::{self, NameIndex},
    store,
};
use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use std::{
    collections::HashMap,
    fs,
    io::Write,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
};

#[cfg(not(target_endian = "little"))]
compile_error!("snapshot.bin stores little-endian vectors");

const MAGIC: &[u8; 8] = b"ROVESNAP";
const FORMAT: u32 = 3;
const FILE_NAME: &str = "snapshot.bin";
const NONE: u32 = u32::MAX;

/// An indexed file, as search needs it (no text: bodies stay in SQLite).
#[derive(Clone)]
pub struct File {
    /// Row id in the `files` table.
    pub id: i64,
    pub path: PathBuf,
    /// Lowercased extension.
    pub ext: String,
    pub size: u64,
    /// Modification time, Unix milliseconds.
    pub modified: u64,
    /// BLAKE3 of the contents, or `metadata:size:modified` for unread formats.
    pub hash: String,
    /// The last index attempt failed, or the contents are not read yet; what is indexed
    /// is an older version, or only the name.
    pub stale: bool,
    /// Byte offsets of PDF page starts in the extracted text.
    pub pages: Vec<usize>,
}

/// A passage of a file; its vector is at the same index in [`Vectors`].
#[derive(Clone)]
pub struct Passage {
    /// Index into [`Snapshot::files`].
    pub file: usize,
    /// Byte range in the file's extracted text.
    pub start: usize,
    pub end: usize,
    pub page: Option<u32>,
    pub page_end: Option<u32>,
}

/// Passage vectors: exact f32 for rescoring, plus int8 codes and per-vector scales
/// for the full scan, which reads a quarter of the bytes.
pub enum Vectors {
    /// Built in memory (tests, and while writing `snapshot.bin`).
    Owned {
        exact: Vec<f32>,
        codes: Vec<i8>,
        scales: Vec<f32>,
    },
    /// Mapped from `snapshot.bin`: `count` vectors starting at byte `offset`.
    Mapped {
        map: Arc<memmap2::Mmap>,
        offset: usize,
        count: usize,
    },
}

impl Vectors {
    /// All exact vectors, back to back, [`DIM`] floats each.
    pub fn as_slice(&self) -> &[f32] {
        match self {
            Self::Owned { exact, .. } => exact,
            // SAFETY: `read` checked that offset is 64-byte aligned within a
            // page-aligned map and that all three sections are inside the map.
            Self::Mapped { map, offset, count } => unsafe {
                std::slice::from_raw_parts(map.as_ptr().add(*offset).cast(), count * DIM)
            },
        }
    }

    /// All int8 codes, [`DIM`] per vector.
    pub fn codes(&self) -> &[i8] {
        match self {
            Self::Owned { codes, .. } => codes,
            // SAFETY: as above; i8 has no alignment requirement.
            Self::Mapped { map, offset, count } => unsafe {
                std::slice::from_raw_parts(
                    map.as_ptr().add(offset + count * DIM * 4).cast(),
                    count * DIM,
                )
            },
        }
    }

    /// One scale per vector: `exact ≈ code * scale`.
    pub fn scales(&self) -> &[f32] {
        match self {
            Self::Owned { scales, .. } => scales,
            // SAFETY: as above; the offset stays 4-byte aligned because DIM is.
            Self::Mapped { map, offset, count } => unsafe {
                std::slice::from_raw_parts(
                    map.as_ptr().add(offset + count * DIM * 5).cast(),
                    *count,
                )
            },
        }
    }
}
impl From<Vec<f32>> for Vectors {
    fn from(exact: Vec<f32>) -> Self {
        let mut codes = Vec::with_capacity(exact.len());
        let mut scales = Vec::with_capacity(exact.len() / DIM);
        for v in exact.chunks(DIM) {
            let (c, s) = crate::vector::quantize(v);
            codes.extend(c);
            scales.push(s);
        }
        Self::Owned {
            exact,
            codes,
            scales,
        }
    }
}

/// Everything search reads for one generation.
pub struct Snapshot {
    pub generation: u64,
    /// Sorted by path.
    pub files: Vec<File>,
    /// Grouped by file.
    pub passages: Vec<Passage>,
    pub vectors: Vectors,
    /// File row id → index into `files`.
    pub ids: HashMap<i64, usize>,
    /// The chosen folders, for the name branch's folder weighting.
    pub roots: Vec<PathBuf>,
    pub names: NameIndex,
    /// Each file's passages as a range of `passages`.
    spans: Vec<(u32, u32)>,
}

impl Snapshot {
    /// Assembles a snapshot. Passages must be grouped by file, as the index stores them.
    pub fn new(
        generation: u64,
        files: Vec<File>,
        passages: Vec<Passage>,
        vectors: Vectors,
        roots: Vec<PathBuf>,
    ) -> Self {
        let names = NameIndex::build(&files, &roots);
        Self::with_names(generation, files, passages, vectors, roots, names)
    }

    fn with_names(
        generation: u64,
        files: Vec<File>,
        passages: Vec<Passage>,
        vectors: Vectors,
        roots: Vec<PathBuf>,
        names: NameIndex,
    ) -> Self {
        let ids = files.iter().enumerate().map(|(i, f)| (f.id, i)).collect();
        let mut spans = vec![(0, 0); files.len()];
        for (i, p) in passages.iter().enumerate() {
            let span = &mut spans[p.file];
            if span.0 == span.1 {
                *span = (i as u32, i as u32 + 1);
            } else {
                debug_assert_eq!(span.1 as usize, i, "passages must be grouped by file");
                span.1 = i as u32 + 1;
            }
        }
        Self {
            generation,
            files,
            passages,
            vectors,
            ids,
            roots,
            names,
            spans,
        }
    }
    /// Starts reading the mapped vector codes and names into memory on another thread,
    /// so the first search after a start or a new generation doesn't wait on page faults.
    pub fn warm(&self) {
        let Vectors::Mapped { map, offset, count } = &self.vectors else {
            return;
        };
        let map = Arc::clone(map);
        let start = offset + count * DIM * 4;
        let _ = map.advise_range(memmap2::Advice::WillNeed, start, map.len() - start);
        thread::spawn(move || {
            let touched = (start..map.len())
                .step_by(4096)
                .fold(0u8, |a, i| a ^ map[i]);
            std::hint::black_box(touched);
        });
    }

    /// Indices into `passages` of `file`'s passages.
    pub fn passages_of(&self, file: usize) -> Range<usize> {
        let (a, b) = self.spans[file];
        a as usize..b as usize
    }

    /// The exact vector of a passage.
    pub fn vector(&self, passage: usize) -> &[f32] {
        &self.vectors.as_slice()[passage * DIM..(passage + 1) * DIM]
    }

    /// Per file: whether it passes the request's folder and type filters.
    pub fn allowed(&self, req: &crate::search::Request) -> Vec<bool> {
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
    /// Read a generation from SQLite into memory. Call inside a read transaction.
    pub fn load(conn: &Connection, identity: &str) -> Result<Self> {
        ensure!(
            store::get(conn, "model")?.as_deref() == Some(identity),
            "index/model mismatch or empty index; run `rove index PATH...` with a compatible \
             model/data directory"
        );
        let generation = store::generation(conn)?;
        let mut files = Vec::new();
        let mut ids = HashMap::new();
        let mut stmt = conn.prepare(
            "SELECT id, path, ext, size, modified, hash, pages,
                    hash = ?1
                    OR EXISTS(SELECT 1 FROM failures WHERE failures.path=files.path)
             FROM files ORDER BY path",
        )?;
        let mut rows = stmt.query([crate::ingest::PENDING])?;
        while let Some(row) = rows.next()? {
            let id = row.get(0)?;
            ids.insert(id, files.len());
            files.push(File {
                id,
                path: store::from_bytes(row.get(1)?),
                ext: row.get(2)?,
                size: u64::try_from(row.get::<_, i64>(3)?)?,
                modified: u64::try_from(row.get::<_, i64>(4)?)?,
                hash: row.get(5)?,
                pages: serde_json::from_str(&row.get::<_, String>(6)?)?,
                stale: row.get(7)?,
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
            let start = usize::try_from(row.get::<_, i64>(1)?)?;
            let end = usize::try_from(row.get::<_, i64>(2)?)?;
            ensure!(start <= end, "invalid chunk offsets");
            vectors.extend(store::decode_vector(&row.get::<_, Vec<u8>>(5)?)?);
            passages.push(Passage {
                file,
                start,
                end,
                page: row.get(3)?,
                page_end: row.get(4)?,
            });
        }
        let roots = store::paths(conn, "SELECT path FROM roots ORDER BY path")?;
        Ok(Self::new(
            generation,
            files,
            passages,
            vectors.into(),
            roots,
        ))
    }
    /// Map the cached generation if it matches the database, rebuilding it otherwise.
    /// Call inside a read transaction so the key and contents agree.
    pub fn open(dir: &Path, conn: &Connection, identity: &str) -> Result<Self> {
        let key = key(conn, identity)?;
        if let Ok(s) = read(&dir.join(FILE_NAME), &key) {
            return Ok(s);
        }
        let s = Self::load(conn, identity)?;
        write(dir, &key, &s)?;
        read(&dir.join(FILE_NAME), &key)
    }
}
/// Writes the cache for the generation `conn` is about to commit, whose key is `key`.
pub fn write_current(dir: &Path, conn: &Connection, identity: &str, key: &str) -> Result<()> {
    write(dir, key, &Snapshot::load(conn, identity)?)
}

/// Rebuild the cache for the current generation (after `rove index` commits).
pub fn refresh(dir: &Path, identity: &str) -> Result<()> {
    let conn = store::read(dir)?;
    conn.execute_batch("BEGIN")?;
    let key = key(&conn, identity)?;
    if read(&dir.join(FILE_NAME), &key).is_err() {
        write(dir, &key, &Snapshot::load(&conn, identity)?)?;
    }
    conn.execute_batch("COMMIT")?;
    Ok(())
}
/// Identifies one published generation of the database for derived indexes.
pub fn key(conn: &Connection, identity: &str) -> Result<String> {
    let generation = store::get(conn, "generation")?.context("missing generation")?;
    let publish = store::get(conn, "publish_id")?.unwrap_or_default();
    // Rowid maxima are O(log n); every publish also bumps the generation.
    let max = |table: &str| -> Result<i64> {
        Ok(conn.query_row(
            &format!("SELECT coalesce(max(rowid),0) FROM {table}"),
            [],
            |r| r.get(0),
        )?)
    };
    Ok(format!(
        "{FORMAT}|{}|{identity}|{generation}|{publish}|{}|{}",
        store::SCHEMA,
        max("files")?,
        max("chunks")?,
    ))
}
struct Out(Vec<u8>);
impl Out {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend(v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend(v.to_le_bytes());
    }
    fn bytes(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        self.0.extend(v);
    }
}
struct In<'a>(&'a [u8]);
impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        ensure!(self.0.len() >= n, "truncated snapshot");
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into()?))
    }
    fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn string(&mut self) -> Result<String> {
        Ok(std::str::from_utf8(self.bytes()?)?.to_owned())
    }
}
fn align(n: usize) -> usize {
    n.div_ceil(64) * 64
}
// Layout: magic, format, key, generation, metadata length, metadata, padding to 64
// bytes, then passages × DIM little-endian f32 vectors, passages × DIM int8 codes,
// passages f32 scales, and the name index (see [`NameIndex`]).
fn write(dir: &Path, key: &str, s: &Snapshot) -> Result<()> {
    let mut meta = Out(Vec::new());
    meta.u64(s.files.len() as u64);
    for f in &s.files {
        meta.u64(f.id as u64);
        meta.bytes(store::path_bytes(&f.path));
        meta.bytes(f.ext.as_bytes());
        meta.u64(f.size);
        meta.u64(f.modified);
        meta.bytes(f.hash.as_bytes());
        meta.u8(u8::from(f.stale));
        meta.u32(f.pages.len() as u32);
        for &p in &f.pages {
            meta.u64(p as u64);
        }
    }
    meta.u64(s.passages.len() as u64);
    for p in &s.passages {
        meta.u32(p.file as u32);
        meta.u64(p.start as u64);
        meta.u64(p.end as u64);
        meta.u32(p.page.unwrap_or(NONE));
        meta.u32(p.page_end.unwrap_or(NONE));
    }
    meta.u32(s.roots.len() as u32);
    for r in &s.roots {
        meta.bytes(store::path_bytes(r));
    }
    let mut head = Out(MAGIC.to_vec());
    head.u32(FORMAT);
    head.bytes(key.as_bytes());
    head.u64(s.generation);
    head.u64(meta.0.len() as u64);
    let body = head.0.len() + meta.0.len();
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    {
        let mut w = std::io::BufWriter::new(tmp.as_file_mut());
        w.write_all(&head.0)?;
        w.write_all(&meta.0)?;
        w.write_all(&vec![0; align(body) - body])?;
        for x in s.vectors.as_slice() {
            w.write_all(&x.to_le_bytes())?;
        }
        for &c in s.vectors.codes() {
            w.write_all(&[c as u8])?;
        }
        for x in s.vectors.scales() {
            w.write_all(&x.to_le_bytes())?;
        }
        w.write_all(s.names.as_bytes())?;
        w.flush()?;
    }
    tmp.as_file().sync_all()?;
    tmp.persist(dir.join(FILE_NAME))?;
    Ok(())
}
fn read(path: &Path, key: &str) -> Result<Snapshot> {
    let file = fs::File::open(path)?;
    // SAFETY: the file is replaced by rename, never rewritten in place, so a mapped
    // generation stays immutable while it is in use.
    let map = Arc::new(unsafe { memmap2::Mmap::map(&file)? });
    let mut r = In(&map);
    ensure!(r.take(8)? == MAGIC, "not a snapshot");
    ensure!(r.u32()? == FORMAT, "snapshot format changed");
    ensure!(
        r.bytes()? == key.as_bytes(),
        "snapshot is for another generation"
    );
    let generation = r.u64()?;
    let meta_len = r.u64()? as usize;
    let offset = align(map.len() - r.0.len() + meta_len);
    let mut r = In(r.take(meta_len)?);
    let files = read_files(&mut r)?;
    let passages = read_passages(&mut r, files.len())?;
    let nroots = r.u32()? as usize;
    let roots = (0..nroots)
        .map(|_| Ok(store::from_bytes(r.bytes()?.to_vec())))
        .collect::<Result<_>>()?;
    let names_start = offset + passages.len() * (DIM * 5 + 4);
    ensure!(
        map.len() >= names_start,
        "snapshot vector section has the wrong size"
    );
    let names = NameIndex::from_bytes(names::Bytes::Mapped(
        Arc::clone(&map),
        names_start..map.len(),
    ))?;
    ensure!(
        names.files() == files.len(),
        "snapshot name index is for other files"
    );
    let vectors = Vectors::Mapped {
        map,
        offset,
        count: passages.len(),
    };
    Ok(Snapshot::with_names(
        generation, files, passages, vectors, roots, names,
    ))
}

fn read_files(r: &mut In) -> Result<Vec<File>> {
    let nfiles = r.u64()? as usize;
    // Capacity is capped: a corrupt count must fail on truncation, not on allocation.
    let mut files = Vec::with_capacity(nfiles.min(1 << 24));
    for _ in 0..nfiles {
        let id = r.u64()? as i64;
        let path = store::from_bytes(r.bytes()?.to_vec());
        let ext = r.string()?;
        let size = r.u64()?;
        let modified = r.u64()?;
        let hash = r.string()?;
        let stale = r.u8()? != 0;
        let n = r.u32()? as usize;
        let pages = (0..n)
            .map(|_| Ok(r.u64()? as usize))
            .collect::<Result<_>>()?;
        files.push(File {
            id,
            path,
            ext,
            size,
            modified,
            hash,
            stale,
            pages,
        });
    }
    Ok(files)
}

fn read_passages(r: &mut In, nfiles: usize) -> Result<Vec<Passage>> {
    let npassages = r.u64()? as usize;
    let mut passages = Vec::with_capacity(npassages.min(1 << 26));
    let page = |v: u32| (v != NONE).then_some(v);
    for _ in 0..npassages {
        let file = r.u32()? as usize;
        ensure!(file < nfiles, "snapshot passage has no file");
        passages.push(Passage {
            file,
            start: r.u64()? as usize,
            end: r.u64()? as usize,
            page: page(r.u32()?),
            page_end: page(r.u32()?),
        });
    }
    Ok(passages)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshot_file_round_trips_and_rejects_other_generations() {
        let dir = tempfile::tempdir().unwrap();
        let files = vec![File {
            id: 7,
            path: "/docs/a.pdf".into(),
            ext: "pdf".into(),
            size: 10,
            modified: 3,
            hash: "h".into(),
            stale: true,
            pages: vec![0, 5],
        }];
        let passages = vec![Passage {
            file: 0,
            start: 0,
            end: 5,
            page: Some(1),
            page_end: None,
        }];
        let vectors: Vec<f32> = (0..DIM).map(|i| i as f32).collect();
        let s = Snapshot::new(
            4,
            files,
            passages,
            vectors.clone().into(),
            vec!["/docs".into()],
        );
        write(dir.path(), "k1", &s).unwrap();
        let r = read(&dir.path().join(FILE_NAME), "k1").unwrap();
        assert!(matches!(r.vectors, Vectors::Mapped { .. }));
        assert_eq!(r.vectors.as_slice(), &vectors[..]);
        assert_eq!(r.vectors.codes(), s.vectors.codes());
        assert_eq!(r.vectors.scales(), s.vectors.scales());
        assert_eq!(r.vectors.codes()[DIM - 1], 127);
        assert_eq!(r.generation, 4);
        assert_eq!(r.files[0].path, PathBuf::from("/docs/a.pdf"));
        assert_eq!(r.files[0].pages, vec![0, 5]);
        assert!(r.files[0].stale);
        assert_eq!(r.passages[0].page, Some(1));
        assert_eq!(r.passages[0].page_end, None);
        assert_eq!(r.roots, vec![PathBuf::from("/docs")]);
        assert_eq!(r.passages_of(0), 0..1);
        assert_eq!(r.names.as_bytes(), s.names.as_bytes());
        let allowed = [true];
        assert_eq!(r.names.search("a", &allowed, 1)[0].0, 0);
        assert!(read(&dir.path().join(FILE_NAME), "k2").is_err());
        let bytes = fs::read(dir.path().join(FILE_NAME)).unwrap();
        fs::write(dir.path().join(FILE_NAME), &bytes[..bytes.len() - 4]).unwrap();
        assert!(read(&dir.path().join(FILE_NAME), "k1").is_err());
    }
}
