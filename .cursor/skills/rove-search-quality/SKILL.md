---
name: rove-search-quality
description: Measures and protects Rove's search quality with the labeled demo-home queries and the quality gate. Use when changing ranking, fusion, chunking, extraction, excerpts or the model, when a search result is wrong or missing, or when the user reports a bad result.
---

# Search quality

Rove must never show a bad result. Quality is measured on `testdata/demo-home` (a
generated fake home folder) with labeled queries in `testdata/demo-home.queries.json`,
and gated against `testdata/demo-home.baseline.json`.

## A result was wrong or missing

1. Reproduce it on demo-home, or build the smallest fake file that shows it (add it via
   `testdata/build_demo_home.py`, never by copying a real user file).
2. Add the query to `testdata/demo-home.queries.json`:

```json
{"query": "security deposit", "kind": "content",
 "expected": ["Documents/Home/Lease agreement - 4120 Linden St.pdf"], "highlight": "$5,925"}
```

   `expected` lists every acceptable file (any one counts); `highlight` must appear in
   the matching result's excerpt. Use `"status": "pending"` for a query that needs a
   feature that doesn't exist yet: it is reported, never gating.
3. Fix the cause, then run the gate.

## Running the gate

`scripts/check.sh --full` ends with the gate. To see scores without the rest:

```bash
scripts/demo.sh eval      # writes .rove-demo/eval.json
python3 scripts/quality_gate.py testdata/demo-home.baseline.json .rove-demo/eval.json
```

Every metric of every mode must be at least its baseline, and hybrid at least the best
single branch. `LOW` lines name what fell.

## The baseline only rises

- When scores improve, copy the new scores into `demo-home.baseline.json` in the same
  commit, and say which queries now pass.
- Never lower a baseline to pass. If a change trades one query for another, the change
  isn't ready.
- Demo-home is small; a gain there that comes from overfitting (special-casing a
  filename, a stopword just for one query) is a regression in disguise.
