@AGENTS.md

# Rove

Local file search for macOS and Linux (a Spotlight/Alfred alternative): names, keywords and
meaning, with highlighted previews. It must be fast and never wrong: a result can be
missing (if the screen says so), but a bad result is a bug. `src/lib.rs` maps the
modules; `README.md` is for users; `docs/SPEC.md` holds the design and the roadmap.

The quality bar is Astral's [uv](https://github.com/astral-sh/uv),
[ruff](https://github.com/astral-sh/ruff) and [ty](https://github.com/astral-sh/ty): their
code, tests, infrastructure and docs. For guidance or inspiration on anything, see how
they do it. They are too large to read whole, so find the relevant files
(`gh search code --repo astral-sh/uv "..."`) and read just those.

## Commands

| Command | When |
|---|---|
| `scripts/check.sh --fast` | While working: format, spelling, `clippy -D warnings` (pedantic). |
| `scripts/check.sh` | Before the pull request: adds all tests. |
| `scripts/check.sh --full` | Search, indexing or extraction changed: adds real-model tests and the quality gate. |
| `scripts/linux.sh` | `src/platform.rs` changed: `check.sh` in a Linux container (Docker). |
| `scripts/cloud-setup.sh` | Never by hand: Cursor runs it to prepare each cloud agent machine. |
| `scripts/equivalence.sh [BASE]` | A refactor: proves the index and 320 searches are unchanged. |
| `target/release/rove --data-dir .rove-demo "query"` | Run it on the demo folder (`scripts/demo.sh` indexes it). |
| `scripts/drive_tui.py .rove-demo "query" OPT-DOWN` | Type into the real search screen and print it. |

Pull requests merge automatically once CI (`scripts/check.sh --full` on macOS and Linux)
passes: `.github/workflows/auto-merge.yml` turns auto-merge on, except for pull requests
that change the checks themselves, which wait for the owner.

## Never

- Send file contents, names or queries off the machine; inference is local.
- Let apps or browser tabs (`src/live.rs`) reach the daemon, the CLI or agents.
- Read or index the user's personal folders; use `testdata/demo-home`.
- Run `scripts/install.sh` or anything that sends Apple events (permission prompts).
- Lower a score in `testdata/demo-home.baseline.json`; raise it when search improves.

## Conventions

- Rust files start with `//!`; lines ≤ 100 characters, functions ≤ 60 lines;
  `#[allow]` needs a `reason`; `unsafe` only for libc calls, with `// SAFETY:`.
- Rove runs on macOS and Linux: code that differs by OS lives in `src/platform.rs`;
  apps and tabs (`src/live.rs`) are macOS only.
- Tests needing the real model are `#[ignore]` and named `real_model_*`.
- Search screen: one key per action, never keys macOS reserves (⌃arrows, ⌘); every
  visible change gets a rendered-screen test.

## Lessons

- A slow answer is not a refusal: when Chrome tabs time out, retry on the next refresh;
  only an explicit macOS denial is permanent.
