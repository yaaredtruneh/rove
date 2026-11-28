@AGENTS.md

# Rove

Local file search for macOS (a Spotlight/Alfred alternative): names, keywords and
meaning, with highlighted previews. It must be fast and never wrong: a result can be
missing (if the screen says so), but a bad result is a bug. `src/lib.rs` maps the
modules; `README.md` is for users; `docs/SPEC.md` holds the design and the roadmap.

## Commands

| Command | When |
|---|---|
| `scripts/check.sh --fast` | Every commit: format, spelling, `clippy -D warnings` (pedantic). |
| `scripts/check.sh` | Every agent stop and before done: adds all tests. |
| `scripts/check.sh --full` | Search, indexing or extraction changed: adds real-model tests and the quality gate. |
| `scripts/equivalence.sh [BASE]` | A refactor: proves the index and 320 searches are unchanged. |
| `target/release/rove --data-dir .rove-demo "query"` | Run it on the demo folder (`scripts/demo.sh` indexes it). |
| `scripts/drive_tui.py .rove-demo "query" OPT-DOWN` | Type into the real search screen and print it. |

Pull requests merge automatically once CI (`scripts/check.sh --full`) passes.

## Never

- Send file contents, names or queries off the machine; inference is local.
- Let apps or browser tabs (`src/live.rs`) reach the daemon, the CLI or agents.
- Read or index the user's personal folders; use `testdata/demo-home`.
- Run `scripts/install.sh` or anything that sends Apple events (permission prompts).
- Lower a score in `testdata/demo-home.baseline.json`; raise it when search improves.

## Conventions

- Rust files start with `//!`; lines ≤ 100 characters, functions ≤ 60 lines;
  `#[allow]` needs a `reason`; `unsafe` only for libc calls, with `// SAFETY:`.
- Tests needing the real model are `#[ignore]` and named `real_model_*`.
- Search screen: one key per action, never keys macOS reserves (⌃arrows, ⌘); every
  visible change gets a rendered-screen test.

## Lessons

- A slow answer is not a refusal: when Chrome tabs time out, retry on the next refresh;
  only an explicit macOS denial is permanent.
