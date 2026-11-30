# Rove

A local Rust CLI for indexed filename, keyword, and semantic file search. One reusable
engine serves a thin CLI over a private Unix socket. No source files are rescanned
on a query, and no network inference or paid service is used.

This is an English-first prototype for macOS and Linux; apps and browser tabs in results
are macOS only. It has no GUI, OCR, cloud integration, file watcher, Windows support, or
packaged release installer yet.

## Try it on your Mac

```sh
scripts/install.sh     # builds and installs the `rove` binary into ~/.cargo/bin
rove                   # first run: choose folders, download the model once, index, search
```

The first run opens the folder screen: a tree of your home folder with a file count on
each folder. Space ticks a folder (everything inside is searched); unticking a folder
inside a ticked one leaves it out, so you can search `~/Home` but not `~/Home/Rove`.
Arrows open and close folders. Build and dependency folders (`node_modules`, `target`,
…), app bundles, and anything a `.roveignore` file matches show a grey ✗: skipped unless
you tick them. A `.roveignore` uses `.gitignore` syntax and applies to its folder and
below; git's own ignore files are not read. Hidden files and `~/Library` are never
searched. Enter starts indexing, shown full screen with progress and time left; search
opens when it finishes.

Search lists files as you type, with a preview of the focused one: the whole document,
opened at the passage that matched (marked in the margin), the query's words highlighted
throughout. Search is always hybrid (name, text and meaning together). One key per action:

| Key | Action |
|---|---|
| ↑ / ↓ | move through results; on an empty query, walk past searches |
| ⌥↑ / ⌥↓ (or the wheel) | scroll the preview |
| ⏎ | open the file or app, or switch to the tab |
| ^O | reveal in Finder (on Linux, open its folder) |
| esc | clear the query; on an empty query, quit |
| ^S | change folders |

Option-Backspace deletes a word, as everywhere on a Mac.

On macOS, installed apps and the open tabs of running browsers (Safari, Chrome, Arc,
Brave, Edge) are listed above the files when they match: "saf" finds Safari, "vsc" Visual Studio
Code, "pull req" the tab you left open. Enter opens the app or switches to the exact
tab. Tabs are read with Apple events, so the first search asks once per browser whether
your terminal may control it. Until you answer, or if you say no, the browser's preview
says so; System Settings › Privacy & Security › Automation changes the answer. Apps and tabs are matched
in the search screen only; they are never indexed, written to disk, or shown to the
command line or agents.

Later, `rove` opens search immediately; Ctrl-S in search (or `rove setup`) reopens the
folder screen. `rove index` re-checks the chosen folders (unchanged files are skipped
without being read). `rove reset` deletes the index and starts over, keeping the
downloaded model. There is no file watcher yet: run `rove index` to pick up edits.

## Try it on demo data

```sh
scripts/demo.sh        # live search over testdata/demo-home, with preview
scripts/demo.sh eval   # score the 80 labeled demo-home queries
```

The demo home is a generated fake home folder (`testdata/build_demo_home.py`). When a
result feels wrong, add the query and the file you expected to
`testdata/demo-home.queries.json`. The design and roadmap are in `docs/SPEC.md`.

## Build and run

Requires Rust 1.92+, `curl` for the first-run model download, and either macOS 14.4+
with Apple command line tools or Linux with a C compiler, `pkg-config` and OpenSSL
headers (`build-essential pkg-config libssl-dev` on Debian/Ubuntu); opening files on
Linux uses `xdg-open`. Cargo downloads open-source dependencies and the static ONNX
Runtime distribution at build time. Inference is explicitly configured for CPU.

```sh
scripts/install.sh                  # or: cargo install --path . --locked
rove                                # first run: choose folders, then search
rove index ~/Projects               # or index folders explicitly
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
for every command. The default is `~/Library/Application Support/Rove` on macOS and
`$XDG_DATA_HOME/rove` (usually `~/.local/share/rove`) on Linux, with private
permissions. A stale socket after abrupt termination is replaced on the next start.

The supplied local demo, when prepared, uses `--data-dir .rove`; it indexes only the
public test fixtures. To select your own files, run `index` explicitly.

## Behavior

- Filename matching splits basenames into case-, accent-, and punctuation-insensitive
  words ("W-2 2023" → w, 2, 2023; "ZoomInstaller" → zoom, installer). Every query word
  must match a word exactly, as a prefix ("offer lett"), within one typo ("sourdoguh"),
  as initials ("vs code"), or the whole name with spaces removed ("zoominstaller").
  Folder names below the indexed root also count, at lower weight. All regular-file
  extensions are eligible, including formats without a content extractor. Directories
  are not results yet.
- Text mode searches extracted text with BM25 (Tantivy): Unicode words, lowercased,
  accent-folded, and English-stemmed ("stopped" finds "stop"). Plain query words are
  ORed after removing common English function words; a query wrapped in double quotes is
  a phrase and preserves all words. This is token search, not regex or substring search.
  In a shell, use `rove '"Second World War"' --mode text`. No query operators are
  executed from user input. Phrases can cross semantic chunk boundaries.
- Semantic mode embeds the query locally, scans int8-quantized passage vectors, and
  rescores the best 4×k files exactly in float32 over all of their passages. There is no
  calibrated relevance threshold: unrelated queries can still return nearest neighbors.
  Scores are not confidence.
- Hybrid mode runs filename, text, and semantic branches concurrently, deduplicates
  files within each branch, then uses weighted reciprocal-rank fusion (k=30). Filename
  matches weigh 2; text weighs 0.5 for queries of up to three content words, 0.4 for four,
  and 0.3 for longer ones; semantic weighs 1. It returns up to `--limit` files, default 10.
  Each branch contributes up to max(50, 5×limit) unique files. A long document cannot fill
  that window with its own chunks.
- Excerpts are computed for returned files only: the passage containing the most distinct
  query terms (ties broken by semantic similarity), starting at a sentence boundary.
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
symlinks. Hidden files/directories, build and dependency folders, bundles, `.roveignore`
matches, folders left out in setup, `~/Library`, and the active data directory are
excluded; a chosen root is always walked even if one of these rules would skip it, except
the data directory. Root arguments are canonicalized: explicitly selecting a root
symlink selects its resolved directory. A file whose size and modification time are
unchanged is skipped without being read. Otherwise it is read once and hashed; identical
content only updates the recorded modification time. Plain-text formats are decoded in
process; PDF and DOCX parsers run in a bounded subprocess. Unsupported formats use
size/mtime metadata without reading their content. Files marked
macOS `SF_DATALESS` remain filename-searchable but their contents are skipped with an
actionable error. Real cloud-provider behavior has not been validated; select downloaded
local files for this prototype.

An index run detects additions, changes, renames, and removals in its selected roots.
It walks first and publishes every name, so the whole tree is findable by name before
any file is read; a document not read yet is listed as stale. New documents then fill
in with their contents, in batches. Each publish is one SQLite transaction followed by a
full-text update; the first and last publishes also write the matching snapshot file,
and the daemon rebuilds it for the batches in between. Queries pin a committed
generation and remap the snapshot on the next request after a generation changes. An
unchanged reindex still updates the freshness timestamp and generation.

Failed extraction preserves prior searchable contents and marks them stale. A newly
failed file remains discoverable by filename. Unreadable files are counted on stderr
and listed by `rove status`, and `rove index` still succeeds: on a real disk some files
(scanned PDFs, locked documents) always fail, so they are not an error. Traversal failures
abort publication rather than interpreting an unreadable subtree as deleted files.
Reindex a parent/root again to detect a file deleted outside an otherwise selected root.

Bounds: one indexing process per data directory; 20 MiB supported-file input, 8 MiB
extracted text/XML, 2,000 PDF pages, 10-second extraction subprocess deadline, and 512 MiB
staging budget per index run. Select smaller roots if the staging limit is exceeded.
Parsers are not a hardened malicious-document sandbox. Indexing runs at reduced process
priority, and model inference uses bounded CPU threads (`--threads`, default 2, per
model). Indexing embeds one passage at a time on several models at once, one per
`--threads` cores and at most four, each holding its own ~200 MB copy of the model. A
single active daemon request bounds concurrent inference; slow clients have read/write
deadlines.

## Model and persistence

- Model: `BAAI/bge-small-en-v1.5`, MIT license, pinned revision
  `5c38ec7c405ec4b44b94cc5a9bb96e735b38267a`.
- Runtime: fastembed 7.6.1 / ONNX Runtime via ort 2.0.0-rc.15, CLS pooling, normalized
  384-dimensional vectors. The documented retrieval instruction is added exactly once
  to queries and never to passages. No result cache is used.
- Local model files are checked against their BLAKE3 manifest; a load hashes them again
  only when a file's size, times or inode changed since the last check. Identity includes
  model file hashes, pooling, dimensions, normalization, and chunker version.
  Incompatible indexes fail clearly; use a fresh data directory and rebuild. No vectors
  from different models mix.
- SQLite (`index.sqlite3`) is the source of truth: metadata, extracted text, and vectors.
  Two indexes are derived from it and rebuilt automatically when they do not match the
  current generation: `text/` (Tantivy BM25) and `snapshot.bin` (file metadata, chunk
  offsets, float32 vectors, int8 codes, and the filename index). The daemon memory-maps
  `snapshot.bin` instead of copying it onto its heap, and never loads document text:
  excerpts read the returned files' text from SQLite. At 171k files / 248k chunks the
  daemon's physical footprint is about 290 MB (842 MB before memory-mapping), plus
  reclaimable mapped pages. ARM64 scans use NEON. A starting daemon answers by name and
  text in about 0.1 s and loads the model on another thread; until then the search screen
  says results by meaning are still loading, and the command line waits for them. When
  they arrive, the focus stays on the file it was on. A failed load is reported (the
  search screen still answers by name and text) and tried again on the next search; a
  model replaced while Rove runs needs `rove stop`. The local socket directory is
  private and peers must have the current UID.

## Checks

One script says whether the tree is good, modeled on how [uv](https://github.com/astral-sh/uv)
and [ruff](https://github.com/astral-sh/ruff) gate changes:

```sh
brew install cargo-nextest typos-cli cargo-deny cargo-shear   # once
scripts/check.sh --fast   # format, spelling, module docs, 100-column lines, Clippy pedantic
scripts/check.sh          # + every test (nextest), advisories and licenses, unused deps
scripts/check.sh --full   # + the real-model lifecycle test and the search-quality gate
```

The quality gate indexes `testdata/demo-home`, runs its 80 labeled queries, and fails if
any mode's score falls below `testdata/demo-home.baseline.json` or hybrid falls below the
best single branch. Raise the baseline when search improves; never lower it to pass.

`scripts/equivalence.sh [COMMIT]` proves a refactor changed nothing: it builds the
commit (default HEAD) alongside this checkout and compares every passage, vector and
labeled search on the demo home folder.

CI (`.github/workflows/ci.yml`) runs `scripts/check.sh --full` on Apple Silicon for every
push and pull request, and a 200,000-file stress run weekly or on demand
(`gh workflow run CI -f files=1000000`). Coding agents follow `AGENTS.md` (how to work,
in any repository) and `CLAUDE.md` (this project), with the `ship`, `verify`,
`code-review` and `simplify` skills in `.claude/skills/`; `docs/WORKFLOW.md` is the
person's side of that loop.

`scripts/stress.py --files N` builds a synthetic tree of N files, hostile on purpose
(20,000 files in one folder, 200 levels deep, odd names, binary and oversized files,
symlink loops, unreadable folders, `node_modules`), then measures the first index, a
no-change reindex, a reindex after 1% churn, search latency, peak memory, and index size.
On an M2 with 8 GB, 100,000 files (2,000 of them text) index in 76 s, nearly all of it
embedding at about 30 ms per passage on two threads; a reindex with no changes takes
2.7 s, and hybrid search 7.9 ms at p95 (name search 3.2 ms). Close other heavy work
first: a run that pushes the Mac into swap measures the swap, not Rove. A larger run
needs a bigger Mac or a Linux server.

`scripts/home.py --files N` measures what a person feels instead, on a tree shaped like
a home folder: photos and music, code projects, and real PDF, DOCX, Markdown and text
documents (about a third of the files have contents). It reports how long until a file
is findable by name during the first index, how long the index takes, the first
searches after a daemon restart, warm latency per mode, memory, and index size. On a
4-core Linux VM, 50,000 files (37,765 passages) took 27 minutes to index, with nothing
findable by name until the end.

## Reproducible benchmarks

The real-model test (`scripts/check.sh --full`) uses only a prepared local model and
never downloads: `ROVE_TEST_MODEL`, else `.rove-demo/model`, else the installed one.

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
exercise full-text search. Each mode/transport has 16 warmups and at least 200 measured searches, with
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
material. Do not equate fixture
success with real-world retrieval accuracy or an absence of irrelevant suggestions.

The proposed warm hybrid p95 ≤100 ms at 100k chunks is a design goal, not a universal
promise. Record hardware, OS, release profile, thread settings, cold load, RSS, index size,
preparation throughput, and any simultaneous workload with measurements. Process-cold
loads may benefit from the OS disk cache; these are not reboot-cold disk measurements.

## References

- [BGE model and query conventions](https://huggingface.co/BAAI/bge-small-en-v1.5)
- [FastEmbed Rust](https://docs.rs/fastembed/7.6.1/fastembed/)
- [Tantivy](https://github.com/quickwit-oss/tantivy)

## Real-corpus comparison suite

The generated `rove bench` experiment above is separate from the real-corpus suite.
See [benchmarks/README.md](benchmarks/README.md) for datasets, alternatives, and metrics.
Use `./benchmarks/run.sh list` and `./benchmarks/run.sh status`; index creation is an
explicit `prepare-indexes` step. `run --all` never creates missing indexes.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option. Unless you explicitly state otherwise, any
contribution you submit for inclusion in Rove is dual licensed as above, without any
additional terms or conditions.
