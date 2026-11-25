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

Current baseline (TREC-COVID, 171k files, 247k chunks, socket p50): name 69 ms, text 58 ms,
semantic 20 ms, hybrid 73 ms; cold start 12.9 s. Hybrid nDCG@10 0.73 vs semantic 0.78.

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
   - `names`: fuzzy match over basenames (in-memory, `nucleo`-style scoring), path as a tiebreak.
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

## 5. Indexing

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
  and other risky parsers; in-process for plain text) → chunk → embed (batched) → commit.
- **Commits**: small batches, each publishing a new generation. Results improve while indexing.
- **Watcher**: FSEvents with a persisted last event ID, so a restart catches up without rescanning.
- **Exclusions**: hidden dirs, `.git`, `node_modules`, `target`, build caches, the data dir,
  plus user rules. Source code is indexed by name by default; contents are opt-in per root.
- **Courtesy**: background QoS, thermal and battery awareness, pause on low power.
- **Embeddings** run on CoreML (Neural Engine) when available, CPU otherwise.

## 6. Storage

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
  English list in `fts_query`.)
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
- Highlights: after retrieval, score the sentences of the best chunk(s) of the focused file
  (keyword overlap + embedding similarity) and return byte ranges for the preview.
  Offsets always refer to the extracted text, with page mapping for PDFs.

## 9. Formats

Now: txt, md, source text, PDF (text layer), DOCX. Next: pptx, xlsx, rtf, html, eml, Pages,
Keynote, Numbers. Later: OCR via Apple Vision for scans and images. Every extractor is
versioned, fuzzed, and bounded (size, pages, time) and runs out of process when it parses
untrusted binary formats.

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
    `rove evaluate --suite demo` runs it in seconds on every PR. The same folder is
    what we use for hands-on testing in `rove tui`; every bad result found by hand
    becomes a new labeled query.
  - *BEIR* (SciFact, FiQA, TREC-COVID) and Tantivy BM25 baseline: nightly.
  - Gate: no metric regression beyond a set tolerance; hybrid ≥ best single branch.
- **Latency**: microbenchmarks (criterion/divan; CodSpeed-style regression tracking) and
  the end-to-end socket/CLI harness at 10k/100k/1M chunks, p50/p95/p99, reported with hardware.
- **Scale**: synthetic 1M-file trees for crawl, watcher catch-up, and memory.

## 11. Roadmap

| Phase | Scope | Exit criteria | Estimate |
|---|---|---|---|
| 0a | Demo home corpus + labeled queries + `evaluate --suite demo`; `rove tui` (live results, preview pane, highlights, open with Enter) on the current engine | You can search the demo home interactively and the suite runs in CI | 3–5 days |
| 0b | Fix measured bottlenecks: snippets only for final results; basename index; mmap vectors; no bodies in RAM; read files once; mtime before hash; tuned fusion weights | Hybrid ≥ best branch on all 3 BEIR sets; hybrid p95 ≤ 30 ms and cold start ≤ 1 s at 171k files | 1 week |
| 1 | Workspace split; query parser and filters; apps; Tantivy; language registry and `Embedder` trait; streaming IPC with cancel; pipelined parallel indexer with batched commits; CoreML embedding | §2 latency targets at 1M chunks; indexing throughput reported | 3–5 weeks |
| 2 | launchd daemon; FSEvents watcher; tiered whole-home indexing; power awareness; more formats | Fresh install: names searchable in < 60 s | 3–4 weeks |
| 3 | Mac GUI: panel, keyboard navigation, preview with highlights, categories | Daily-driver beta | 4–6 weeks |
| 4 | OCR, images, more languages, network/cloud contents | — | later |
