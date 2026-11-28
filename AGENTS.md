# Rove: notes for coding agents

Rove is a local file search for macOS (a Spotlight/Alfred alternative): names, keywords
and meaning, with highlighted previews. It must be fast and never wrong: a result can be
missing (if the screen says so), but a bad result is a bug. `src/lib.rs` maps the
modules; `README.md` is for users; `docs/SPEC.md` holds the design and the roadmap.

## Commands

| Command | When |
|---|---|
| `scripts/check.sh --fast` | Every commit (git hook) and every agent stop (agent hook). `cargo fmt --check`, spelling, docs, `cargo clippy --all-targets -- -D warnings` (pedantic). |
| `scripts/check.sh` | Before saying work is done. Adds every test (`cargo nextest`, doc tests) and dependency checks. |
| `scripts/check.sh --full` | When indexing, search or extraction changed. Adds real-model tests and the quality gate. |
| `scripts/equivalence.sh [BASE]` | After a refactor: proves the index and 320 searches are unchanged. |
| `scripts/stress.py --files N` | Large hostile trees; see the `rove-stress-test` skill. |
| `scripts/demo.sh` | Search the demo home folder interactively. |
| `scripts/drive_tui.py .rove-demo "query" OPT-DOWN` | Type into the real search screen and print it (after `demo.sh` has indexed). |

Run cargo with `source "$HOME/.cargo/env" && export CARGO_TARGET_DIR="$PWD/target"`.
Enable the git hook once per clone: `git config core.hooksPath scripts/hooks`.
CI (`.github/workflows/ci.yml`) runs `check.sh --full` on every push and pull request.

## Workflow

Plan first for anything bigger than a small fix; once the plan is approved, follow the
`ship-feature` skill. Verifying means running the change, not just compiling it: query
the demo folder with `target/release/rove --data-dir .rove-demo "…"`, or drive the search
screen, and report what you saw. If the same check still fails after three rounds of
fixes, stop and ask: the approach is probably wrong. A flaky test gets a root cause, not
a sleep or a retry; if none is found, delete it and say why in the commit.

## This machine has 8 GB of memory

The user's Mac froze once when builds, real-model tests and a stress run overlapped.

- One heavy job at a time: a release build, `check.sh --full`, `equivalence.sh` and
  `stress.py` each take most of the machine. Never start one in the background while
  another runs.
- Check `sysctl vm.swapusage` before a stress run; numbers measured while swapping are
  wrong, so discard them.
- Leave no processes behind. Daemons started by tests exit when their data directory is
  deleted; anything else you start, stop.
- Runs bigger than 100,000 files belong in CI: `gh workflow run CI -f files=1000000`.

## Never

- Send file contents, names or queries off the machine; inference is local.
- Let apps, windows or tabs (`src/live.rs`) reach the daemon, the CLI or agents: they
  live in the search screen's process only.
- Read or index the user's personal folders (`~/Documents`, `~/Desktop`, …) unless the
  user asks in this conversation. Use `testdata/demo-home` or a temporary tree.
- Run `scripts/install.sh`; the user installs.
- Run scripts that send Apple events (tab reading or switching): they raise macOS
  permission prompts. Test those with rendered screens and parsing tests; the user
  checks them live.
- Lower a score in `testdata/demo-home.baseline.json` to make the gate pass.
- Edit a check to make your change pass it (a test, the gate, `REVIEW.md`, a hook)
  without saying so to the user.
- Use `git worktree remove --force` or other forced cleanups.

## Code

- Every Rust file starts with a `//!` comment saying what the module is for.
- Lines are at most 100 characters; functions at most 60 lines.
- `#[allow]` only with a `reason = "…"` a reader would accept; prefer fixing the code.
- Comments state constraints the code can't show. Never narrate the next line or explain
  how the code came to be ("loop over the files", "changed to fix the slowdown").
- `unsafe` only for libc calls, each with a `// SAFETY:` comment.
- Errors are `anyhow::Result` with context for a person: "cannot access root ~/Notes",
  not "stat failed".
- Test names are sentences about behavior: `killed_indexing_keeps_the_index_whole`.
  Tests needing the real model are `#[ignore]` and named `real_model_*`.
- Names are plain words (`documents`, `unreadable`), not abbreviations (`docs`, `ur`).

## Done means

1. The checks above passed, you ran the change, and you reported what you ran and saw.
2. README and SPEC describe the new behavior.
3. The commit message says what changed for the user, in clauses separated by
   semicolons, and ends with a `Verified:` line naming the checks run.
4. The summary to the user leads with the outcome and says what was not verified.

## Lessons

When the user corrects you, or a check or review catches something this repository could
have warned you about, fix it at the strongest level that fits, in the same commit: a
test or lint, else a hook, else a line in this file, a `.cursor/rules` file, the skill
that was wrong, or `REVIEW.md`. One concrete line with its reason, no history. Tell the
user what you recorded. Delete lines a check now enforces; keep this file under 150 lines.

- A slow answer is not a refusal: when a live source (Chrome tabs) times out, retry on the
  next refresh; only an explicit macOS denial is permanent.
