# Rove design spec

Status: draft v1 (2026-11-24). This is the plan we build against. Change it deliberately,
in the same PR as the code that motivates the change.

## 1. Product

Rove is a local, private launcher that finds files and applications on a Mac and opens
them. You type, suggestions appear instantly, and the focused suggestion shows a preview
with the matching passage highlighted.

What makes it different from Spotlight and Alfred is **content search that understands
meaning**: "computer science princeton" finds the CV and highlights its education section;
"pdf unreasonable effectiveness" finds the Wigner paper. Any attribute that narrows the
set (name, content, type, location, date, app) is a way to search.

Non-goals for now: network volumes, cloud-only (dataless) file contents, OCR, image
semantics, web results, actions/plugins.

## 2. Targets

| Metric | Target | Notes |
|---|---|---|
| Keystroke → first results (names, apps, recents) | p95 ≤ 10 ms | Engine time, warm daemon |
| Keystroke → fused results | p95 ≤ 50 ms at 1M chunks | Includes query embedding |
| Daemon cold start | ≤ 300 ms at 1M chunks | mmap, no full-text load |
| Daemon RSS (idle) | ≤ 150 MB + mmapped index pages | Index pages are reclaimable |
| Name search coverage | Whole home + /Applications within 60 s of install | Tier 0 |
| Hybrid quality | ≥ best single branch on every eval corpus | Hard gate in CI |

Current baseline (2026-11-29, Linux VM, 4-core Xeon Sapphire Rapids, 16 GB, 2 threads):

- TREC-COVID, 171k files, 248k chunks, socket p50/p95: name 0.1/0.4 ms, text 3.9/6.1 ms,
  semantic 16.7/20.2 ms, hybrid 18.1/23.4 ms; daemon cold start 1.0 s. nDCG@10: hybrid
  0.77, semantic 0.76, text 0.64, Tantivy BM25 0.58. SciFact: hybrid 0.72, semantic 0.70.
- Generated 100k chunks (`rove bench --ipc`), socket p95: name 8.3 ms, hybrid 9.5 ms;
  daemon cold start 2.0 s; idle RSS 397 MB anonymous + 232 MB file-backed.
- `scripts/stress.py --files 200000`: first index 74 s, no-change reindex 2.9 s, peak RSS
  446 MB. On CI's macOS runner (M1, 3 cores, 7 GB): 221 s, 25 s, 706 MB.

Misses: cold start and idle RSS are several times over target; 1M chunks is unmeasured
(`rove bench` stops at 100k).

## 3. Architecture

```
rove (CLI) ─┐
            ├─ IPC (Unix socket; length-prefixed frames; streaming + cancel) ─► roved
GUI (later) ┘
roved = launchd user agent
  ├─ engine     query parse → branches in parallel → fusion → staged results
  ├─ indexer    crawler + FSEvents watcher → priority scheduler → extract pool → embed pool
  └─ storage    SQLite metadata · Tantivy BM25 · mmap vectors · zstd text store
```

Crates (one workspace):

- `rove-core`: types, query parser, ranking, storage traits. No I/O policy.
- `rove-index`: crawler, watcher, extractors, chunker, embedders, scheduler.
- `rove-daemon`: process lifecycle, IPC, snapshot swapping.
- `rove-cli`: thin client. Also hosts `bench`/`evaluate` developer commands.

All front ends are thin clients of the daemon and never shell out to the CLI:

- **`rove tui`** (ratatui, ships first): a search box with results updating as you type,
  and a preview pane with highlighted passages. It exists to test how searching feels
  as early as possible, and stays as a power-user and debugging tool.
- **Mac app** (Phase 3): native SwiftUI inside an AppKit `NSPanel` (floating,
  non-activating, global hotkey), PDFKit for PDF previews with highlights, Quick Look
  as the fallback for other formats. It talks to `roved` over the same IPC protocol.
  Web-based shells (Tauri/Electron) were rejected: slower to appear on a hotkey, heavier,
  and harder to make feel like Spotlight.

## 4. Query path

1. **Parse.** Extract filters and leave the remainder as free text:
   `type:pdf` / bare known type words (`pdf`, `docx`, `app`), `in:PATH`, dates
   (`today`, `last week`, `2023`). A bare type word is both a filter and a soft term
   (it also boosts files whose names contain it).
2. **Plan.** Choose branches and weights from query shape: 1–2 short tokens lean towards
   names/apps; longer natural-language queries lean towards semantic.
3. **Branches** run concurrently over one pinned snapshot:
   - `apps`: installed `.app` bundles (name, display name, aliases), frequency-ranked.
   - `names`: word index over basenames (case, accent, punctuation, and camelCase
     insensitive): exact, prefix, one-typo, initials, and spaces-removed matches; folder
     names below the root at lower weight. Every query word must match.
   - `bm25`: Tantivy, language-aware analyzers (see §7).
   - `semantic`: exact scan over int8 vectors, f32 rescore of the top candidates, max per file.
4. **Fuse.** Weighted reciprocal-rank fusion per branch, plus priors: recency
   (last opened), frequency, location (Desktop/Documents/Downloads). Weights are
   tuned against the eval sets, never hand-picked by feel, and versioned.
5. **Stream.** Stage 1 (apps/names/recents) is sent as soon as it is ready; stage 2
   replaces it with the fused list. A new query on the same connection cancels the old one.
6. **Highlight lazily.** Snippets and highlight ranges are computed only for returned
   results, and sentence-level highlights only for the focused result (separate
   `preview` request), so cost does not scale with the candidate count.

### Search signals

People remember different things about a file, so every kind of memory should work as a
key. Most are **soft signals that boost**, not hard filters, because memory is fuzzy:
"tax return 2017" should find the 2017 return even though it was modified in 2018.

| What people remember | Example | Signal |
|---|---|---|
| Words inside | "computer science princeton" | BM25 + semantic |
| Meaning | "where did I go to university" | Semantic |
| Name, or part of it | "cv", "sourd", "zoom installer" | Fuzzy, punctuation-insensitive name match |
| Kind of file | "pdf", "python", "image", "app" | Type filter / boost |
| Kind of document | "tax return", "receipt", "invoice", "lease" | Document-class label assigned at index time |
| When | "2017", "march", "last week", "yesterday" | Boost files created, modified, or opened then, files whose name or content mentions that date, and folders named for it |
| Where | "on my desktop", "in downloads", `in:~/Work` | Location filter / boost |
| Who | "from Sam", "Priya's doc" | Email/AirDrop sender, author metadata, names in content |
| Where from | "the one I downloaded from Chase" | `kMDItemWhereFroms` download source |
| Habit | the file you open every Monday | Open frequency and recency (local history) |
| Finder tags | "red", "important" | Finder tags |
| What it looks or sounds like | "picture of a table", "jazz" | Image and audio embeddings (§9) |

The query parser extracts these from free text ("PDF Sam sent me last week" → type pdf,
person Sam, date range), leaves the rest as content terms, and shows what it understood
as chips in the UI so the user can see and remove them.

### Learning from use

Each Rove gets better for its user, entirely on the device:

- **Signals**: the result opened after each query, dwell, reformulations (a query
  rephrased before the right file was found), and results skipped.
- **Query memory**: a query that led to a file boosts that file for the same or a similar
  query next time ("cv" → the 2024 CV). The cheapest and strongest personal signal.
- **Personal vocabulary**: aliases learned from use ("the cabin" → a folder, "Lola" → a
  person), proposed as chips the user can confirm.
- **Ranking**: fusion weights and priors become a small learning-to-rank model over
  branch ranks, recency, frequency, and location, trained locally on these signals.
- **Proof**: history doubles as a private eval set, so a ranking change is kept only if
  it improves this user's own past searches.

History never leaves the machine and is cleared with the index.

### Commands

The search box also runs quick commands, like a launcher. Read-only commands answer as
you type; anything that changes the system needs Enter, and destructive ones a
confirmation. A `>` prefix runs any shell command with its output in the preview.

| Group | Examples |
|---|---|
| This Mac | `whoami`, `date`, "time in tokyo", `uptime`, battery, disk space, macOS version, hostname |
| Network | `ping HOST` (live), local and public IP, Wi-Fi network, DNS lookup, "port 3000" (which process) |
| Calculate | `2*(3+4)`, "15% of 80", "5 km in miles", "0x1f in decimal", dates ("days until dec 25") |
| Apps and processes | Quit or force-quit an app, top CPU and memory users, "kill port 3000" |
| System actions | Lock screen, sleep, empty Trash, dark mode, volume and mute, eject disks, Wi-Fi and Bluetooth on/off |
| Files | Latest download, recent files, copy path, open in Terminal / VS Code / Finder, Quick Look |
| Developer | `git status` of a repository result, `> any shell command` |
| Words | Define a word (macOS dictionary, offline), spelling, web search fallback ("g QUERY") |
| Clipboard | Clipboard history and snippets (opt-in, stored locally) |

## 5. Indexing

The index is persistent: it lives in `~/Library/Application Support/Rove` (on Linux,
`~/.local/share/rove`) and survives
quitting the UI, stopping the daemon, and rebooting. Today it updates only when
`rove index` runs. In the target design a launchd agent starts the daemon at login and
an FSEvents watcher applies additions, edits, renames, and deletions within seconds,
whether or not a UI is open.

### First run and settings

1. `rove` downloads the model with a progress bar.
2. It asks what to index: Documents, Desktop, and Downloads are preselected; iCloud Drive,
   other folders, and mounted network volumes are listed but unticked; sensitive
   folders and types (keychains, `.ssh`, password exports) are excluded by default.
3. Indexing starts in the background and the search box opens straight away.
4. A settings screen (`^S` in the TUI, ⌘, in the Mac app) changes folders, exclusions,
   agent access (§13), and power use, and shows indexing progress and errors.

Everything in setup and settings is also a command, for scripts and agents:
`rove setup`, `rove roots list|add|remove`, `rove exclude add|remove`,
`rove config get|set`, `rove status`.

### Installation

`curl -LsSf https://<domain>/install.sh | sh` installs a signed binary (like uv), plus
`brew install rove`. Both are generated by cargo-dist from GitHub releases. The Mac app
ships separately as a notarized download.

Tiers make a large disk feel instantly searchable:

| Tier | What | When | Typical time |
|---|---|---|---|
| 0 | Names + metadata for all files and apps | Install, then watcher | Seconds |
| 1 | Text extraction + BM25 for documents | Immediately, priority order | Minutes |
| 2 | Embeddings | Idle or on AC power, priority order | Background |

- **Priority**: recently opened/modified first, then Desktop, Documents, Downloads, then the rest.
- **Change detection**: `(dev, inode, size, mtime)` first; hash only when that changes.
  Read each file once (hash and extract from the same buffer).
- **Pipeline**: bounded channels between crawl → extract (process pool only for PDF/DOCX
  and other risky parsers; in-process for plain text) → chunk → embed → commit. Today:
  names are published after the walk; passages are embedded one at a time (batching pads
  to the longest passage and is slower) on up to four single-session workers.
- **Commits**: small batches, each publishing a new generation. Results improve while indexing.
- **Watcher**: FSEvents with a persisted last event ID, so a restart catches up without rescanning.
- **Exclusions**: hidden entries, `~/Library` and the data dir are never indexed. Build
  and dependency folders, bundles and `.roveignore` matches (gitignore syntax, per
  folder) are skipped by default and shown greyed in setup; ticking one overrides it.
  Git's ignore files are not read: "not committed" is not "not worth searching". Source code is indexed by name by default; contents are opt-in per root.
- **Edits**: a changed file is re-extracted and re-chunked in full (milliseconds). Each
  new chunk's text is hashed and looked up in the embedding cache; matches reuse their
  vector, and only new hashes are embedded. Old chunk rows are deleted and new rows
  (with new offsets) inserted in one transaction; the vector store tombstones the old
  vectors and appends new ones. No diffing of old and new chunks is needed: identical
  text means an identical vector.
- **Stable chunk boundaries**: for reuse to work, a local edit must not shift every later
  boundary. Boundaries are content-defined: a chunk ends at a page break, a heading, or
  a paragraph end chosen by a local rule (e.g. the paragraph hash, with minimum and
  maximum sizes, as in content-defined chunking for deduplication), never by a token
  count running from the start of the file. Boundaries re-synchronize right after the
  edited region, so an edit changes the chunk containing it plus the neighbors whose
  overlap includes it, typically one to three chunks. The file's BM25 row is replaced.
- **Renames and moves**: matched by content hash and inode; the record moves, nothing is re-extracted.
- **Courtesy**: background QoS, thermal and battery awareness, pause on low power.

### Caches

Every cache key includes everything that produced the value (content hash, extractor
or model version, index generation), so a cache can be missed but never stale.

Benchmarks report three conditions separately:
- **Warm**: daemon running, model loaded, index pages in RAM. Steady-state typing.
- **Process-cold**: first search after the daemon starts (login, `rove stop`, upgrade);
  pays model and index loading, but the OS may still have files cached.
- **Disk-cold**: first search after a reboot or `sudo purge`; everything comes from the SSD.

Rove's own result and query-embedding caches are disabled when measuring engine speed,
so repeated benchmark queries measure the engine, not the cache; cache hit rates and
cache-on latency are reported as a separate measurement.

| Cache | Key | Saves |
|---|---|---|
| Extracted text | content hash + extractor version | Re-parsing on rename, move, or chunker/model change |
| Chunk embeddings | model id + hash of chunk text | Re-embedding unchanged chunks after edits; most of indexing cost |
| Query embeddings | model id + query text (in-memory LRU) | A few ms per keystroke when backspacing or recalling history |
| Results | query + mode + filters + generation (in-memory LRU) | Repeated queries; cleared when the index changes |
| Previews | path + content hash | Thumbnails, rendered pages, highlight ranges |

Index files are memory-mapped, so the OS page cache keeps hot data in RAM without a
separate cache.
- **Embeddings** run on CoreML (Neural Engine) when available, CPU otherwise.

## 6. Storage

Today (after Phase 0b): SQLite (`index.sqlite3`) is the source of truth for metadata,
extracted text, and vectors. Two indexes are derived from it, each recording the key of
the generation it reflects (format version, schema, model identity, generation, maximum
row IDs); a reader that finds a different key rebuilds it from SQLite:

- `text/`: Tantivy BM25 over extracted text, updated incrementally by `rove index`.
- `snapshot.bin`: file metadata, chunk offsets, f32 vectors, int8 codes, scales, and the
  filename index for one generation, memory-mapped by the daemon. Rewritten whole on
  every publish, which costs O(index); append-only segments replace it with the watcher
  (Phase 2).

The target layout:

- **SQLite**: files, apps, roots, failures, usage (open counts, last opened), meta.
- **Tantivy**: full text with offsets and per-language fields. Replaces FTS5.
- **Vectors**: append-only segment files of `[int8; D]` plus a per-vector scale, and f32
  copies for rescoring; memory-mapped; tombstones for deletes; compaction in the background.
  Exact scan is the default up to ~1M chunks; add an HNSW index only when measured necessary.
- **Text store**: zstd-compressed extracted text keyed by file id, for excerpts and preview.
  Not held in RAM.
- Every derived artifact records the identity of what produced it (extractor version,
  chunker version, model id + file hashes). A mismatch triggers background re-derivation,
  not a hard failure.

### Memory (8–16 GB laptops)

The index is not "in RAM" in the sense of being copied onto the daemon's heap. The daemon
holds the model and compact metadata; vectors and full text are memory-mapped files that
the OS keeps in its page cache while they are used and drops under memory pressure
(clean pages are free to evict and re-read).

| Part | Size | Where |
|---|---|---|
| Embedding model and runtime | ~150 MB | Heap |
| File metadata, chunk offsets, name index | ~0.6 KB per file | Heap |
| int8 vectors (scanned every query) | 388 B per chunk: 96 MB at 248k chunks | Mapped |
| f32 vectors (rescoring a few hundred) | 1.5 KB per chunk, mostly untouched | Mapped |
| Full-text index | ~0.35 KB per file | Mapped |
| Extracted text | not loaded; read for returned results only | SQLite |

Measured at 171k files / 248k chunks (M2, 8 GB): physical footprint 289 MB, down from
842 MB when vectors and all text were loaded onto the heap. Next steps toward the
§2 budget: load the model lazily and unload it after idle minutes; move f32 vectors to a
separate file; compact paths and hashes. Under heavy memory pressure (Chrome, an IDE,
and Rove on 8 GB) evicted vector pages add page-in latency to the next queries; this is
measured as its own condition.

## 7. Languages (English first, extensible)

English is the only shipped language at first, but no component hard-codes it.
Adding a language means adding data and a registry entry, not changing the engine.

- **`Language` registry** (`rove-core::lang`): a table of supported languages, each with
  an analyzer config (tokenizer, lowercasing/folding, stemmer, stopwords), and an optional
  preferred embedding model. English is the only entry initially.
- **Detection**: each document (and long chunk) gets a detected language stored in
  metadata (e.g. `whatlang`/`lingua`); queries are detected too, with the UI locale as a
  fallback for short queries. Undetected or unsupported text falls back to a
  language-neutral analyzer (Unicode tokenize + fold, no stemming), so it is still searchable.
- **BM25**: one Tantivy field per supported language plus a neutral field. A query searches
  the neutral field and the fields of its likely languages.
- **Stopwords** live in per-language data files, not in code. (Today they are a hard-coded
  English list in `search.rs`, and the full-text analyzer uses Tantivy's English stemmer.)
- **Embeddings**: an `Embedder` trait with `id()`, `dim()`, `embed_query()`, and
  `embed_passages()`. Query/passage prefixes are part of the embedder, not the engine.
  The vector store is keyed by embedder id, so a multilingual model can be added as a
  second vector space (used for non-English chunks, or swapped in globally) without
  mixing incompatible vectors.
- **Tests**: every language entry ships with a fixture set and queries in the eval suite.

## 8. Chunking and highlighting

- Retrieval chunks: ~300 tokens, ~40 overlap (current), structure-aware (headings,
  sections, pages, paragraphs), with title/path context prepended for embedding only.
  Size and overlap are tuned on the eval suite; the chunker version is part of the index identity.
- **Structure first, models where structure is missing.** Most formats already carry
  structure: DOCX styles (headings, paragraphs, lists, tables), Markdown headings,
  HTML elements, slide boundaries, spreadsheet sheets and rows. A parser turns each
  file into blocks (heading, paragraph, list, table, page), and chunks are packed from
  whole blocks, so a chunk is a semantically complete unit without any model.
  PDFs lack reliable structure; layout analysis (font sizes, spacing, columns) recovers
  most of it.
- **Model-assisted chunking** where it pays: a small local language model can decide
  section boundaries in messy PDFs and write a one-line context for each chunk
  ("Lease, termination section") that is prepended before embedding (contextual
  retrieval). Cost is the constraint: a home folder can hold on the order of 100M
  tokens, far more than a local model can read quickly on a laptop, so this runs in
  the background on high-value documents only, and its output is cached by content
  hash so it is computed once and stays deterministic. Adopted only if the eval shows
  a gain over structural chunking.
- Highlights: after retrieval, score the sentences of the best chunk(s) of the focused file
  (keyword overlap + embedding similarity) and return byte ranges for the preview.
  Offsets always refer to the extracted text, with page mapping for PDFs.

### Previews

Vectors hold no text. The preview reads the stored extracted text (or the original
file) and uses the chunk's byte offsets and page to position and highlight it.

Why not just open the file path? The Mac app does, for display: it renders the original
PDF or document from its path. But match offsets refer to the extracted text, and
re-extracting a PDF on every keystroke is slow and can differ from what was indexed, so
positions and highlights always come from the stored extracted text, mapped onto the
rendered page. The terminal shows the stored text directly.

- **Scrolling**: the preview requests the full extracted text (or a page window) on
  demand and opens at the match; ⌥↑/⌥↓ and the mouse wheel scroll the whole document.
- **Fidelity**: the terminal shows extracted text (and, later, rendered pages and images
  through terminal graphics protocols). The Mac app renders the original file (PDFKit,
  Quick Look) and highlights the matched text on the actual page.
- **Editing**: previews are read-only. `e` opens the file in the user's editor at the
  matched line (`$EDITOR +LINE`, or `code -g FILE:LINE`); the watcher reindexes on save.

## 9. Formats, apps, and images

Content is extracted today from txt, md/markdown, rst, py, c, h, PDF (text layer), and
DOCX. Every other file is searchable by name only. Next: all common source and config
text (rs, js, ts, go, java, swift, json, yaml, toml, html, csv), then pptx, xlsx, rtf, eml,
Pages, Keynote, Numbers. Every extractor is versioned, fuzzed, and bounded (size, pages,
time) and runs out of process when it parses untrusted binary formats.

- **Apps**: `.app` bundles are single results, never descended into. `/Applications`,
  `/System/Applications`, and `~/Applications` are indexed by default. Names come from
  `CFBundleDisplayName`/`CFBundleName`, with aliases (`1Password` ↔ "onepassword",
  `Visual Studio Code` ↔ "vs code", initials). Enter launches the app. Apps rank first
  for short queries, boosted by how often they are launched.
- **Type words**: the query parser maps type words to filters (`pdf`, `docx`, `app`,
  `image`, `python`/`py`, `type:c`). Bare ambiguous words like "c" only filter when
  written as `type:c`.
- **Images** (target: first public release):
  - *Preview*: thumbnails in the TUI via terminal image protocols (iTerm2, Kitty,
    WezTerm, Ghostty; `ratatui-image`), Quick Look in the Mac app.
  - *Text in images*: OCR with Apple Vision for screenshots, photographed receipts, and
    scanned PDFs. The text joins the normal BM25 and semantic indexes.
  - *Visual search*: an image–text embedding model (e.g. MobileCLIP or SigLIP) embeds
    images and queries into one space, so "a picture of a table" finds photos of tables.
    Separate vector space from the text model; evaluated with its own labeled set of
    real photos (the demo home's images are placeholders today).
  - *Photos library*: Apple Photos keeps images inside a library package; index it
    through PhotoKit with permission rather than reading the package's files directly.
- **Audio** (target: first public release if feasible):
  - *Metadata*: artist, album, and genre tags (ID3/MP4) make "jazz" or "Miles Davis"
    work for music cheaply.
  - *Speech*: on-device transcription (Whisper via whisper.cpp) for voice memos,
    recorded meetings, and lectures; transcripts join the text indexes with timestamps,
    so the preview can jump to the moment.
  - *Sound*: an audio–text embedding model (e.g. CLAP) for "rain sounds" or "piano"
    when there are no useful tags.
- **Free, local models only**: every model runs on-device with a license that allows
  redistribution. Each is evaluated like the text embedder (§10) before it ships.

## 10. Testing and benchmarks

- **Unit/property**: chunk offsets, extraction, query parsing, fusion (`proptest`).
- **Snapshot**: query parse and ranking outputs on fixtures (`insta`).
- **Fuzzing**: extractors (`cargo-fuzz`).
- **Quality**:
  - *Known-item file search* (primary): the **demo home** (`testdata/demo-home/`), a
    realistic fake home folder of a few hundred files (CVs, cover letters, invoices,
    receipts, tax forms, bank statements, papers, lecture notes, meeting notes, recipes,
    travel plans, slides, spreadsheets, code projects, downloads clutter, and apps),
    mixing PDF, DOCX, Markdown, and text, with realistic names and folder structure.
    `testdata/demo-home.queries.json` maps each query to its expected file(s) and,
    where relevant, the passage that should be highlighted. It covers name, content,
    paraphrase, filter (`pdf ...`), typo, and partial-as-you-type queries.
    `rove evaluate --queries testdata/demo-home.queries.json` (or `scripts/demo.sh eval`) runs it in seconds on every PR. The same folder is
    what we use for hands-on testing in `rove tui`; every bad result found by hand
    becomes a new labeled query.
  - *BEIR* (SciFact, FiQA, TREC-COVID) and Tantivy BM25 baseline: nightly.
  - *Embedding model comparison*: behind the `Embedder` trait, each candidate model
    indexes the same corpora into its own data directory; a report compares quality
    (demo home + BEIR), query latency, indexing throughput, RAM, and disk. Candidates:
    bge-small-en-v1.5 (current), bge-base, gte-small, snowflake-arctic-embed-s,
    nomic-embed-text-v1.5, multilingual-e5-small, and a static Model2Vec model. The demo
    suite must grow to a few hundred queries to separate good models reliably.
  - Gate: no metric regression beyond a set tolerance; hybrid ≥ best single branch.
  - *Fusion tuning*: `benchmarks/tune_fusion.py` fetches each branch's top 50 once per
    query and sweeps weights offline against BEIR; the demo suite is swept with the same
    candidates. Weights change only when both improve or hold.
- **Measurement conditions**: fanless laptops throttle under sustained load (query
  embedding went from 11 to 15 ms over minutes of benchmarking on the M2 Air), so
  latency comparisons run old and new builds interleaved on the same machine state, and
  reports include load average and memory pressure.
- **Latency**: microbenchmarks (criterion/divan; CodSpeed-style regression tracking) and
  the end-to-end socket/CLI harness at 10k/100k/1M chunks, p50/p95/p99, reported with hardware.
- **Scale**: synthetic 1M-file trees for crawl, watcher catch-up, and memory.

## 11. Terminal interface

`rove` with no arguments opens the TUI; `rove QUERY` prints paths for scripts. Both start
the daemon if needed (replacing one from a different build); `rove stop` stops it.

One key per action, and only actions a person needs; a new action earns a key only by
being used often. Search is always hybrid: modes are a debugging aid (`rove --mode`),
not a choice the person should have to make. Keys macOS takes for itself (^↑/^↓ for
Mission Control, ^←/^→ for Spaces) are never used.

| Key | Action |
|---|---|
| typing / paste | Search as you type; pasted text is one edit, newlines become spaces |
| ↑ ↓ | Move through results; on an empty box, walk past searches (typing keeps one) |
| ⌥↑ ⌥↓, wheel | Scroll the preview |
| ⏎ | Open the file or app, or switch to the tab |
| ^O | Reveal in Finder |
| esc | Clear; on an empty box, quit (^C also quits, unadvertised) |
| ^S | Change folders |
| ⌥⌫ | Delete a word |

**Folders sidebar** (planned, replacing the `^S` folder screen): a collapsible panel listing indexed roots as a tree, each
with its state (indexed with file count, indexing with progress, failures, excluded).
Space toggles a folder in or out of the index, `a` adds a folder, and ⏎ scopes the
search to that folder. The footer always shows a one-line summary, e.g.
"12,431 files · indexing Downloads 43%".

History stores searches that led somewhere (opened, revealed, cleared with results, or
active at quit), newest last, deduplicated, at most 500, in the private data directory.
Later it doubles as local ranking feedback: which query led to which opened file.

## 12. Voice input

People will dictate queries with tools like Wispr Flow, which insert whole phrases at
once. That changes the queries more than the interface:

- **Longer, conversational queries with filler**: "um, find that PDF Sam sent me about
  the lease". The parser drops fillers and politeness, and long queries lean towards
  semantic search.
- **People, time, and provenance**: "from Sam", "last week", "that I downloaded
  yesterday". Needs sender/author metadata, download source (`kMDItemWhereFroms`), and
  date parsing, which help typed queries too.
- **Questions, not keywords**: "when does my lease end?" The preview should lead with
  the answering sentence (§8 highlighting), and later can show the extracted answer
  itself above the results.
- **Verbs**: "open my CV", "show the Japan itinerary in Finder", "email the W-2 to
  Sam". Leading verbs map to actions on the top result.
- **Reliability**: dictated text arrives in bursts; queries coalesce to the latest, and
  pasted newlines never trigger Enter.

## 13. Agents

Agents are a second kind of user: they search far more often than people, never get
tired of reading results, and need structured, passage-level answers. "The fastest way
for an agent to find anything on your Mac" is a story in its own right.

- **Interfaces** (all thin layers over the same daemon, so offering every one is cheap):
  - *CLI*: `rove QUERY --json` (versioned, stable schema) today, plus `rove read PATH
    --pages 2-3`. Any agent that can run shell commands (Claude Code, Codex, Cursor)
    can use it with no setup.
  - *Agent skill*: a short instructions file (e.g. a Claude Skill / `AGENTS.md` snippet)
    that teaches an agent when and how to call the CLI. Loads few tokens until needed.
  - *MCP*: `rove mcp`, a Model Context Protocol server over stdio exposing `search`
    (query, filters, limit → files with passages, offsets, pages, scores), `read` (path +
    byte or page range → text), and `similar` (path → related files). Needed for apps
    without a shell, such as Claude Desktop.
- **Where things run**:
  - *Agent app on the laptop* (Claude Desktop, Claude Code, Codex, Cursor): the model
    runs in the cloud, but the agent app runs locally and starts `rove mcp` (or calls
    `rove`) as a local process. Files and the index never leave the Mac; only passages
    the agent chooses to read are sent to the model provider, as part of the
    conversation.
  - *Cloud agent, files on the laptop*: needs an explicit bridge. The daemon exposes an
    authenticated remote MCP endpoint through a relay, limited to agent-granted roots.
    Later; privacy-sensitive.
  - *Rove next to the files*: run the same engine on a server, NAS, shared drive, or
    the VM where a cloud coding agent works. The agent and Rove are colocated there.
- **What agents need that people don't**: passages rather than whole files, exact
  offsets for citation, a batch of queries per call, deterministic ordering, and low
  enough latency to search dozens of times per task.
- **Safety**: agents see only roots the user grants to agents (separate from indexing
  roots), sensitive folders and types (tax, health, passwords, keys) excluded by default,
  read-only access, and a local log of agent queries the user can review.
- **Proof-of-concept tasks** (each becomes a demo and an eval):
  - "When does my lease let me give notice, and how much?" Answered with a citation to
    the clause.
  - "Fill in this rental application from my documents." Pulls name, employer, salary,
    and address from the CV, offer letter, and W-2, citing each one.
  - "Total my freelance invoices this year and list unpaid ones."
  - "What did we decide about protobuf, and who owns the follow-ups?" Across meeting notes.
  - "Attach my latest CV to a reply to this recruiter." Chooses the newest CV, not the 2019 one.
  - "Prepare a packet for my accountant": every tax document for 2023 in one folder.

## 14. Roadmap

Done: demo home corpus and labeled suite, `rove evaluate --queries`, `rove tui` with
preview, history, and mode switching; `rove` as a single command with an auto-started
daemon.

Phase 0b results (M2, 8 GB; TREC-COVID is 171k files / 248k chunks):

| Measure | Before | After |
|---|---|---|
| Hybrid nDCG@10, SciFact / FiQA / TREC-COVID | 0.710 / 0.348 / 0.716 | 0.722 / 0.390 / 0.771 |
| Hybrid ≥ best branch on all three | No (FiQA, TREC-COVID) | Yes (+0.026 / +0.008 / +0.011) |
| Text branch nDCG@10, same order | 0.668 / 0.231 / 0.568 | 0.688 / 0.252 / 0.638 |
| Demo home hybrid S@1 / S@3 / highlights | 0.89 / 0.94 / 38 of 41 | 0.95 / 0.99 / 40 of 41 |
| Daemon cold start, TREC-COVID | 13.9 s | 0.7–1.1 s |
| Physical footprint, TREC-COVID | 842 MB | 289 MB |
| Text branch p50, TREC-COVID | 42 ms | 1–4 ms |
| Vector scan p50, TREC-COVID | 12 ms | 5–7 ms |

Done in 0b: Tantivy BM25 with English stemming (brought forward from 1b, because SQLite
FTS5 alone took 42 ms on long questions); memory-mapped snapshot with int8 scan and f32
rescoring (brought forward); filename word index with prefix, typo, initials, and
compact matching; excerpts for returned files only, at sentence starts; no text in RAM;
size and mtime checked before reading; in-process plain-text extraction; length-aware
fusion weights. Not met: hybrid p95 ≤ 30 ms on TREC-COVID. Engine work other than query
embedding is 3–8 ms, but CPU embedding takes 7–18 ms depending on thermal state, and p95
reached 46 ms under memory pressure. CoreML embedding and the query-embedding cache
(Phase 1b) are the next levers. Remaining demo misses need answer-passage selection
(a reranker), not retrieval: "why did the robots stop reporting position" finds the
right file but shows the summary instead of the cause.

Principle: get each capability working end to end first, then make it as good as
possible; every phase ends with a demo that feels different (its "aha"), not only a
better benchmark. Estimates are engineering effort; so far, agent-built phases have
taken days of calendar time, and the limit is testing on real files.

Done in 0c: `scripts/install.sh`; first run of `rove` asks which folders to index
(Documents, Desktop, Downloads suggested, any path addable), downloads the model once,
indexes with progress, and opens search; `rove setup` adds folders; `rove index` with no
paths re-checks the chosen folders; no-change re-index skips loading the model (0.02 s).

| Phase | Scope | Aha (exit demo) | Estimate |
|---|---|---|---|
| 1a Live | Apps as results; **open windows and browser tabs as results** (Chrome, Safari, Arc, Edge: titles and URLs; Enter jumps to the tab), ranked with files; app preview lists windows and tabs, browsable with arrows; in the terminal | "flight booking" with Google Flights open → the tab, next to the confirmation PDF; "chrome" → its windows and tabs | 1–2 weeks |
| 1b Always fresh | launchd daemon; FSEvents watcher; names-first indexing (filenames searchable in seconds, contents fill in behind); power awareness | Save a new document, search a sentence from it a second later; whole home searchable by name in < 60 s | 1–2 weeks |
| 1c Mac panel | SwiftUI prototype on the same daemon: global hotkey, floating panel, keyboard navigation, real previews (PDF page with the highlight, window thumbnails, tabs) | Hotkey, type, see the lease page with the clause highlighted; replaces Spotlight for a day | 1–2 weeks |
| 1d Images | Thumbnails, OCR, visual search, Photos library; previews in the panel and in image-capable terminals (Kitty, Ghostty, WezTerm, iTerm2) | "a picture of a table" → photos of tables; "apple store receipt" → the photographed receipt | 2–3 weeks |
| 1e Instant answers | CoreML embedding, query-embedding cache, answer-passage reranker, streaming results with cancel | Semantic results land as fast as names; "why did the robots stop reporting position" highlights the cause | 2–3 weeks |
| 1f Signals | Dates, locations, document classes, download source, Finder tags, sender, open history; query chips | "the PDF Sam sent me last week"; "tax return 2017" | 1–2 weeks |
| 1g Agents | `rove read`, agent skill file, `rove mcp`; read-only, granted roots, logged | Claude fills a rental application from your documents, with citations | 1 week |
| 1h Commands | Quick commands typed into the same search box, results shown in the preview (see §4 "Commands") | "ping google.com" shows live latency in the preview; "port 3000" → the process, Enter to quit it | 1–2 weeks |
| v1 | Signed installer (cargo-dist, Homebrew, curl); settings; crash and error reporting that stays local; launch video in `docs/DEMOS.md` works end to end | A stranger installs it and finds a file in under a minute | 1–2 weeks |
| 2 | Scale and breadth: 1M+ chunks, workspace split, language registry, embedding model comparison, audio (music tags, transcripts), daily-driver GUI polish | — | after v1 |
| 3 | Everywhere: phone and voice, cloud contents, learning from use, answers above results | — | later |
