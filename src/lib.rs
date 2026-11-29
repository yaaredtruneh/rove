//! Rove: local search over your files by name, words and meaning.
//!
//! # How the pieces fit
//!
//! Indexing, run by `rove index` or after setup:
//!
//! - [`walk`] decides which files under the chosen folders are indexed.
//! - [`ingest`] runs an index pass: for each changed file, [`extract`] gets its text,
//!   [`chunk`] splits it into passages, and [`model`] embeds them.
//! - [`store`] is the SQLite index, the single source of truth. Every published change
//!   bumps its generation number.
//! - Two search files are derived from it and rebuilt whenever they are stale:
//!   [`snapshot`] (filenames, passage offsets and vectors, memory-mapped by the daemon)
//!   and [`fulltext`] (a Tantivy keyword index).
//!
//! Searching:
//!
//! - [`daemon`] keeps the model and search files loaded and answers queries over a
//!   Unix socket, reloading when the generation changes.
//! - [`search`] runs a query against three branches ([`names`] for filenames,
//!   [`fulltext`] for words, [`vector`] arithmetic over the snapshot for meaning) and
//!   fuses their rankings. [`excerpt`] picks the passage shown for each result.
//!
//! Screens: [`tui`] is interactive search with a [`preview`] pane, [`setup`] the folder
//! screen, [`progress`] the indexing view; [`ui`] holds what they share. [`commands`]
//! implements each `rove` command on top of all this.
//!
//! [`bench`] and [`eval`] measure speed and quality during development. [`platform`]
//! holds what differs between macOS and Linux.

use std::time::Instant;

/// Milliseconds since `t`, as reported in timings.
pub fn elapsed_ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.
}

pub mod bench;
pub mod chunk;
pub mod commands;
pub mod daemon;
pub mod eval;
pub mod excerpt;
pub mod extract;
pub mod fulltext;
pub mod ingest;
pub mod live;
pub mod model;
pub mod names;
pub mod platform;
pub mod preview;
pub mod progress;
pub mod search;
pub mod setup;
pub mod snapshot;
pub mod store;
pub mod tui;
pub mod ui;
pub mod vector;
pub mod walk;
