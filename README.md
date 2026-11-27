# Rove

A local Rust CLI for indexed filename, keyword, and semantic file search. One reusable
engine serves a thin CLI over a private Unix socket. No source files are rescanned
on a query, and no network inference or paid service is used.

This is an English-first macOS prototype. It has no GUI, OCR, cloud integration,
file watcher, or packaged installer yet.

## Try it

```sh
scripts/demo.sh        # live search over testdata/demo-home, with preview
scripts/demo.sh eval   # score the 80 labeled demo-home queries
```

The demo home is a generated fake home folder (`testdata/build_demo_home.py`). When a
result feels wrong, add the query and the file you expected to
`testdata/demo-home.queries.json`. The design and roadmap are in `docs/SPEC.md`.

## Build and run

Requires Rust 1.92+, Apple command line tools, macOS 14.4+, and `curl` for the
first-run model download. Cargo downloads open-source dependencies and the static ONNX
Runtime CPU/CoreML distribution at build time. Inference is explicitly configured for CPU.

```sh
cargo install --path . --locked     # installs `rove` into ~/.cargo/bin
rove index ~/Documents              # first run also downloads the model (~130 MB)
rove                                # interactive search
```

One-shot searches print paths, so they compose with other tools:

```sh
rove "essay about world war ii"
rove "tax documents" --in ~/Documents --type pdf
rove "princeton" --json
rove "princeton" --print0 | xargs -0 open
rove "Princeton" --mode text
rove status
rove stop
```

`rove` and `rove QUERY` start a background daemon when none is running and leave it
running, so later searches are instant. A daemon from a different build of `rove`
(after a rebuild or reinstall) is replaced automatically. `rove stop` stops it;
`rove daemon` runs it in the foreground for debugging. Its log is `daemon.log` in the
data directory. Searches never download or index. Rerun `rove index` to pick up file
changes; a running daemon serves the new index on the next query.

`--data-dir DIR` selects an isolated model/index/socket identity. Use the same directory
for every command. The default is `~/Library/Application Support/Rove`, with private
permissions. A stale socket after abrupt termination is replaced on the next start.

The supplied local demo, when prepared, uses `--data-dir .rove`; it indexes only the
public test fixtures. To select your own files, run `index` explicitly.

## Behavior

- Filename matching is case-insensitive substring matching over cached indexed paths;
  basename matches rank above directory-only matches. All regular-file extensions are
  eligible, including formats without a content extractor. Directories are not results.
- Text mode searches extracted text using SQLite FTS5 Unicode word tokenization and
  BM25. Plain query words are ORed after removing common English function words;
  a query wrapped in double quotes is a token phrase and preserves all words.
  This is token search, not ripgrep-compatible regex or arbitrary substring search.
  In a shell, use `rove '"Second World War"' --mode text`. No FTS operators are
  executed from unquoted user input. Phrases can cross semantic chunk boundaries.
- Semantic mode embeds the query locally and uses exact float32 cosine ranking over
  normalized precomputed passage vectors. There is no calibrated relevance threshold:
  unrelated queries can still return nearest neighbors. Scores are not confidence.
- Hybrid mode runs filename, text, and semantic branches concurrently, deduplicates
  files within each branch, then uses reciprocal-rank fusion (k=60). It returns up to
  `--limit` files, default 10. Each branch contributes up to max(50, 5×limit) unique files.
  A long document cannot fill that window with its own chunks.
- Directory and extension filters apply before branch top-k. Directories must exist
  when specified by the CLI. File types are case-insensitive, e.g. `--type pdf`.
- Default stdout contains paths, one per line; names containing newlines require
  `--print0` or `--json`. Diagnostics and indexing progress go to stderr. `--json` and
  `--print0` conflict. JSON envelope version 1 includes paths, excerpts, extracted-text
  UTF-8 byte offsets, PDF physical page ranges (1-based), source hash/size/mtime,
  generation, stale state, branches, and timings. Excerpts are capped at 2,000 characters
  with an explicit `excerpt_truncated` flag; offsets describe the full source passage. DOCX offsets are not page numbers.
- Unix filenames that are not valid UTF-8 have a lossy JSON display path plus reversible
  `path_bytes_hex`. Path output and `--print0` preserve original bytes. A non-UTF-8
  directory filter cannot currently be transported in the JSON IPC protocol. The tested
  APFS volume rejects invalid UTF-8 filenames; raw-byte conversion is unit-tested.
- Queries equal to subcommand names can be passed after `--`.

## Ingestion and chunking

TXT, Markdown, UTF-8 Python/C/header/reStructuredText source, text-bearing PDFs, and DOCX are supported. PDF extraction uses
`pdf-extract`; DOCX extraction reads paragraph/run text from the bounded ZIP XML member.
Images, drawings, Word headers/footers/comments, and advanced layout interpretation are
not indexed. Scans without text fail clearly; OCR and Excel content are deferred.

Text extraction preserves PDF page starts and original extracted-text offsets. Chunking
uses the actual model tokenizer, targeting 300 tokens and approximately 40-token overlap.
It prefers paragraph/sentence boundaries in the latter half of the window, honors Markdown
headings, and caps prepended title/heading context at 64 tokens. Short documents can remain
one chunk. PDF pages are location metadata, not mandatory chunk boundaries. No LLM rewrites
or invents passage text. Column ordering and paragraph quality depend on extraction.
These defaults need evaluation on representative selected documents, not just fixtures.

`index PATH...` explicitly traverses only those roots, without following discovered
symlinks. Hidden files/directories, `.git`, `node_modules`, `target`, and the active data
directory are excluded. Root arguments are canonicalized: explicitly selecting a root
symlink selects its resolved directory. Files are hashed for incremental ingestion;
unsupported formats use size/mtime metadata without reading their content. Files marked
macOS `SF_DATALESS` remain filename-searchable but their contents are skipped with an
actionable error. Real cloud-provider behavior has not been validated; select downloaded
local files for this prototype.

An index run detects additions, changes, renames, and removals in its selected roots.
It publishes one SQLite transaction; queries pin a committed generation and reload
in-memory vectors on the next request after a generation changes. That first request
pays reload latency, disclosed separately from steady-state benchmarks. An unchanged
reindex still updates the freshness timestamp and generation.

Failed extraction preserves prior searchable contents and marks them stale. A newly
failed file remains discoverable by filename. Errors appear in stderr and `status`;
the command exits nonzero even when successful files were committed. Traversal failures
abort publication rather than interpreting an unreadable subtree as deleted files.
Reindex a parent/root again to detect a file deleted outside an otherwise selected root.

Bounds: one indexing process per data directory; 20 MiB supported-file input, 8 MiB
extracted text/XML, 2,000 PDF pages, 10-second extraction subprocess deadline, and 512 MiB
staging budget per index run. Select smaller roots if the staging limit is exceeded.
Parsers are not a hardened malicious-document sandbox. Indexing runs at reduced process
priority, and model inference uses bounded CPU threads (`--threads`, default 2). A single
active daemon request bounds concurrent inference; slow clients have read/write deadlines.

## Model and persistence

- Model: `BAAI/bge-small-en-v1.5`, MIT license, pinned revision
  `5c38ec7c405ec4b44b94cc5a9bb96e735b38267a`.
- Runtime: fastembed 7.6.1 / ONNX Runtime via ort 2.0.0-rc.15, CLS pooling, normalized
  384-dimensional vectors. The documented retrieval instruction is added exactly once
  to queries and never to passages. No result cache is used.
- Local model files are checksummed on load. Identity includes model file hashes,
  pooling, dimensions, normalization, and chunker version. Incompatible indexes fail
  clearly; use a fresh data directory and rebuild. No vectors from different models mix.
- SQLite stores metadata, full document text, FTS, and vector blobs. The daemon loads
  a contiguous exact-search vector array and metadata/text into memory. ARM64 exact
  lookup uses NEON dot products; minor floating-point rounding differs from scalar sums. 100k vectors
  alone occupy 153.6 MB; full daemon memory is higher. Cold startup differs from warm
  CLI latency. The local socket directory is private and peers must have the current UID.

## Tests and reproducible benchmarks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --release --locked
# Opt-in real-model test: uses only this prepared local model, never downloads.
ROVE_TEST_MODEL="$HOME/Library/Application Support/Rove/model" \
  cargo test --release --test end_to_end -- --ignored --test-threads=1
```

For isolated performance measurements, choose a fresh directory outside your real index:

```sh
rove --data-dir /tmp/rove-perf model fetch
# Direct experiment: batch-embed distinct generated passages; retain vectors on disk.
rove --data-dir /tmp/rove-perf bench --chunks 10000 --runs 200 > semantic-10k.json
rove --data-dir /tmp/rove-perf bench --chunks 100000 --runs 200 > semantic-100k.json
# Build a persistent performance-only index from those precomputed vectors.
rove --data-dir /tmp/rove-perf bench --chunks 100000 --prepare
rove --data-dir /tmp/rove-perf daemon
# In another terminal: isolated branches plus hybrid, direct/socket/real CLI processes.
rove --data-dir /tmp/rove-perf bench --ipc --runs 200 > engine-100k.json
```

Repeat `--prepare --chunks 10000` and `bench --ipc` for 10k. Preparation refuses to overwrite
a non-benchmark index. Generated passages differ in topic, wording, site, year, and numerical
observations; they are artificial performance inputs, not retrieval-quality evidence.
The benchmark includes both topic queries and filename queries whose common terms also
exercise FTS. Each mode/transport has 16 warmups and at least 200 measured searches, with
p50/p95/p99 stage timings. Concurrent branch durations are not added together. CLI-process
timing includes process startup, transport, engine work, serialization, and output capture.

For labeled quality, use a separate data directory and index only `tests/fixtures`:

```sh
rove --data-dir /tmp/rove-quality model fetch
rove --data-dir /tmp/rove-quality index ./tests/fixtures
rove --data-dir /tmp/rove-quality evaluate > quality.json
```

The labels contain 30 positive queries plus four unrelated queries, with per-query
outcomes and excerpts for name/text/semantic/hybrid. The fixtures are authored CC0 test
material. The initial direct experiment (`evaluate --direct`) uses a simple token-overlap
baseline; the final evaluation uses the real FTS and fusion engine. Do not equate fixture
success with real-world retrieval accuracy or an absence of irrelevant suggestions.

The proposed warm hybrid p95 ≤100 ms at 100k chunks is a design goal, not a universal
promise. Record hardware, OS, release profile, thread settings, cold load, RSS, index size,
preparation throughput, and any simultaneous workload with measurements. Process-cold
loads may benefit from the OS disk cache; these are not reboot-cold disk measurements.

## References

- [BGE model and query conventions](https://huggingface.co/BAAI/bge-small-en-v1.5)
- [FastEmbed Rust](https://docs.rs/fastembed/7.6.1/fastembed/)
- [SQLite FTS5](https://sqlite.org/fts5.html)

## Real-corpus comparison suite

The generated `rove bench` experiment above is separate from the real-corpus suite.
See [benchmarks/README.md](benchmarks/README.md) for datasets, alternatives, and metrics.
Use `./benchmarks/run.sh list` and `./benchmarks/run.sh status`; index creation is an
explicit `prepare-indexes` step. `run --all` never creates missing indexes.
