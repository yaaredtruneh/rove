---
name: ship
description: Takes an approved plan to a pull request - implement, verify, review, simplify, verify again, open the PR, watch CI. Use when the user approves a plan or asks to ship.
---

# Ship

1. Implement the approved plan. If the plan turns out wrong, stop and re-plan with the
   user.
2. Run the `verify` skill; fix failures.
3. Run the `code-review` skill; fix what it finds and verify again. At most three passes.
4. Run the `simplify` skill once.
5. Run the `verify` skill again.
6. Commit (message as `AGENTS.md` describes under Done means), push the branch, and open
   a pull request with `gh pr create --fill`.
7. If `CLAUDE.md` says pull requests merge automatically, run
   `gh pr merge --auto --squash`, unless the pull request changes the checks themselves
   (see Never in `AGENTS.md`); then leave it for the user and say so.
8. Watch CI with `gh pr checks --watch`. Fix and push, at most three times for the same
   failure; then stop and report what you tried.
