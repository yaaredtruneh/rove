//! The SQLite index: the source of truth for everything Rove knows.
//!
//! Tables: `files` (one row per indexed file, with its extracted text), `chunks`
//! (passages and their vectors), `failures` (files that could not be read, with why),
//! `roots` and `excludes` (the folders chosen in setup), and `meta` (schema version,
//! model identity, and the generation number). Every published change increments the
//! generation; the search files (`snapshot.bin`, `text/`) record the generation they
//! were built from, so a stale one is detected and rebuilt rather than trusted.
//!
//! Paths are stored as raw bytes: macOS paths need not be valid UTF-8.

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{
    ffi::OsString,
    fs,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::PermissionsExt,
    },
    path::{Path, PathBuf},
    time::Duration,
};

/// Bumped when the tables change incompatibly.
pub const SCHEMA: &str = "1";

const TABLES: &str = "
PRAGMA journal_mode=WAL;
PRAGMA foreign_keys=ON;
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS files(
    id INTEGER PRIMARY KEY,
    path BLOB UNIQUE NOT NULL,
    display_path TEXT NOT NULL,
    ext TEXT NOT NULL,
    hash TEXT NOT NULL,
    size INTEGER NOT NULL,
    modified INTEGER NOT NULL,
    body TEXT NOT NULL,
    pages TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS chunks(
    id INTEGER PRIMARY KEY,
    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    start INTEGER NOT NULL,
    end INTEGER NOT NULL,
    page INTEGER,
    page_end INTEGER,
    vector BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS chunks_file ON chunks(file_id);
CREATE VIRTUAL TABLE IF NOT EXISTS fts USING fts5(body, tokenize='unicode61');
CREATE TABLE IF NOT EXISTS failures(path BLOB PRIMARY KEY, error TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS roots(path BLOB PRIMARY KEY, indexed_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS excludes(path BLOB PRIMARY KEY);
";

/// Creates the data directory readable only by this user.
pub fn private_dir(dir: &Path) -> Result<()> {
    if dir.exists() {
        ensure!(
            !fs::symlink_metadata(dir)?.file_type().is_symlink(),
            "data directory cannot be a symlink"
        );
    }
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Opens (creating if needed) the index for writing.
pub fn open(dir: &Path) -> Result<Connection> {
    private_dir(dir)?;
    let path = dir.join("index.sqlite3");
    ensure!(!path.is_symlink(), "index cannot be a symlink");
    let conn = Connection::open(&path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch(TABLES)?;
    if let Some(schema) = get(&conn, "schema")? {
        ensure!(
            schema == SCHEMA,
            "incompatible index schema; use a new data directory"
        );
    } else {
        set(&conn, "schema", SCHEMA)?;
        set(&conn, "generation", "0")?;
    }
    Ok(conn)
}

/// Opens an existing index read-only.
pub fn read(dir: &Path) -> Result<Connection> {
    let conn =
        Connection::open_with_flags(dir.join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| anyhow::anyhow!("index unavailable; run `rove index PATH...`: {e}"))?;
    conn.busy_timeout(Duration::from_secs(5))?;
    ensure!(
        get(&conn, "schema")?.as_deref() == Some(SCHEMA),
        "incompatible schema"
    );
    Ok(conn)
}

/// A `meta` value.
pub fn get(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
        .optional()?)
}

/// Sets a `meta` value.
pub fn set(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [key, value],
    )?;
    Ok(())
}

/// The current generation number.
pub fn generation(conn: &Connection) -> Result<u64> {
    Ok(get(conn, "generation")?
        .context("missing generation")?
        .parse()?)
}

/// The extracted text of an indexed file; byte offsets in results refer to it.
pub fn body(conn: &Connection, path: &Path) -> Result<Option<String>> {
    Ok(conn
        .prepare_cached("SELECT body FROM files WHERE path=?1")?
        .query_row([path_bytes(path)], |r| r.get(0))
        .optional()?)
}

/// A path as stored.
pub fn path_bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

/// A stored path.
pub fn from_bytes(bytes: Vec<u8>) -> PathBuf {
    OsString::from_vec(bytes).into()
}

/// The paths returned by a query whose only column is a path.
pub fn paths(conn: &Connection, sql: &str) -> Result<Vec<PathBuf>> {
    let mut stmt = conn.prepare(sql)?;
    let paths = stmt
        .query_map([], |r| r.get::<_, Vec<u8>>(0))?
        .map(|r| r.map(from_bytes))
        .collect::<rusqlite::Result<_>>()?;
    Ok(paths)
}

/// Deletes a file's row (its chunks cascade) and any failure recorded for it.
/// Returns the deleted row id.
pub fn remove_file(conn: &Connection, path: &Path) -> Result<Option<i64>> {
    let id = conn
        .query_row(
            "DELETE FROM files WHERE path=?1 RETURNING id",
            [path_bytes(path)],
            |r| r.get(0),
        )
        .optional()?;
    conn.execute("DELETE FROM failures WHERE path=?1", [path_bytes(path)])?;
    Ok(id)
}

/// A vector as stored: little-endian f32s.
pub fn vector_bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// A stored vector, checked for the model's dimension and finite values.
pub fn decode_vector(bytes: &[u8]) -> Result<Vec<f32>> {
    ensure!(
        bytes.len() == crate::model::DIM * 4,
        "corrupt vector dimensions"
    );
    let v: Vec<_> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    ensure!(v.iter().all(|x| x.is_finite()), "nonfinite index vector");
    Ok(v)
}

/// Folders inside chosen roots that the user excluded. Empty for indexes made before
/// exclusions existed.
pub fn excludes(conn: &Connection) -> Result<Vec<PathBuf>> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='excludes')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(Vec::new());
    }
    paths(conn, "SELECT path FROM excludes ORDER BY path")
}

/// Replaces the excluded folders.
pub fn set_excludes(dir: &Path, paths: &[PathBuf]) -> Result<()> {
    let mut conn = open(dir)?;
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM excludes", [])?;
    for path in paths {
        tx.execute(
            "INSERT OR IGNORE INTO excludes VALUES(?1)",
            [path_bytes(path)],
        )?;
    }
    tx.commit()?;
    Ok(())
}
