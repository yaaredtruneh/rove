---
name: ship-feature
description: Takes an approved plan to a pull request. Use when the user approves a plan or asks to ship a feature.
---

# Ship Feature

1. Implement the approved plan.
2. Run the test and lint commands from `AGENTS.md` and run `/code-review` against `main`.
   Fix any bugs or failures (max 2 review passes).
3. Run `/simplify` once on modified files.
4. Re-run the test and lint commands one final time to confirm zero regressions. If the
   change was meant to alter no behavior (a refactor), this includes
   `scripts/equivalence.sh`; a difference means it is not a refactor.
5. Commit any changes to `AGENTS.md`, `CLAUDE.md`, `REVIEW.md`, `.claude/` or `.github/`
   yourself (`/ship` won't), then run `/ship` to commit the rest, open the PR and fix
   failing checks. Never merge; the user reviews, tests and merges.
