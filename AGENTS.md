# Rove: notes for coding agents

Rove is a local file search for macOS (a Spotlight/Alfred alternative): names, keywords
and meaning, with highlighted previews. It must be fast and never wrong: a result can be
missing (if the screen says so), but a bad result is a bug. `src/lib.rs` maps the
modules; `README.md` is for users; `docs/SPEC.md` holds the design and the roadmap.

## Commands

| Command | When |
|---|---|
| `scripts/check.sh --fast` | Runs on every commit (the hook). Format, spelling, docs, lints. |
| `scripts/check.sh` | Before saying work is done. Adds every test and dependency checks. |
| `scripts/check.sh --full` | When indexing, search or extraction changed. Adds real-model tests and the quality gate. |
| `scripts/equivalence.sh [BASE]` | After a refactor: proves the index and 320 searches are unchanged. |
| `scripts/stress.py --files N` | Large hostile trees; see the `rove-stress-test` skill. |
| `scripts/demo.sh` | Search the demo home folder interactively. |

Run cargo with `source "$HOME/.cargo/env" && export CARGO_TARGET_DIR="$PWD/target"`.
Enable the hook once per clone: `git config core.hooksPath scripts/hooks`.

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
- Use `git worktree remove --force` or other forced cleanups.

## Done means

1. `scripts/check.sh` passes, plus `--full` if search, indexing or extraction changed,
   plus `scripts/equivalence.sh` if the change was meant to change nothing.
2. README and SPEC describe the new behavior.
3. A commit message says what changed for the user, in clauses separated by semicolons.
4. The summary to the user leads with the outcome and says what was not verified.
