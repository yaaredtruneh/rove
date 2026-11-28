---
name: ship-feature
description: Takes an approved plan to a draft pull request. Use when the user approves a plan or asks to ship a feature.
---

# Ship Feature

1. Implement the approved plan.
2. Run the test and lint commands from `AGENTS.md` and run `/code-review` against `main`.
   Fix any bugs or failures (max 2 review passes).
3. Run `/simplify` once on modified files.
4. Re-run the test and lint commands one final time to confirm zero regressions.
5. Run `/commit-push-pr` to commit, push, and open a draft PR.
