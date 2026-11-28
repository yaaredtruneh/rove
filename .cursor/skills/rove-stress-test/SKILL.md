---
name: rove-stress-test
description: Runs and reads Rove's large-filesystem stress test (scripts/stress.py) locally or in CI, without freezing the machine. Use when testing on huge folders, measuring indexing or search speed, checking memory, or investigating a slowdown.
---

# Stress testing

`scripts/stress.py --files N` builds a hostile tree (20,000 files in one folder, 200
levels deep, odd and invalid names, binary and 300 MB files, symlink loops, unreadable
folders, `node_modules`) and measures first index, no-change reindex, reindex after 1%
churn, search latency per mode, peak memory and index size. JSON goes to stdout.

## Locally (up to 100,000 files)

1. Nothing else heavy running, and swap mostly free:
   `sysctl vm.swapusage`. Numbers taken while swapping measure the swap; discard them.
2. `cargo build --release`, then `python3 scripts/stress.py --files 100000 > stress.json`.
   `--keep --work DIR` keeps the tree to profile; delete it afterwards.

## Bigger runs: CI

```bash
gh workflow run CI -f files=1000000
gh run watch          # then download the stress-N artifact
```

The weekly schedule runs 200,000 files.

## Reading the numbers (M2, 8 GB, 2 threads)

| Measure | 100,000 files | Grows with |
|---|---|---|
| First index | 76 s | text passages (~30 ms each); the walk is ~2 s |
| No-change reindex | 2.7 s | files |
| Name search p95 | 3.2 ms | files |
| Hybrid search p95 | 7.9 ms | files and passages |
| Daemon cold load | 0.85 s | index size |

Anything growing faster than its column is a bug: compare two sizes (say 50,000 and
100,000) before concluding.

## Finding the slow part

Profile the running process with macOS `sample`:

```bash
target/release/rove --data-dir DIR index TREE &
sample $! 20 -file /tmp/rove-sample.txt
```

Read "Sort by top of stack". ONNX Runtime frames (`MlasSgemm…`, `Compute16`) are
embedding; `lstat`/`read` is the walk; `sqlite3…` is publishing.
