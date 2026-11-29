---
name: ship
description: Takes an approved plan to a merged pull request - implement, one verify-and-review loop, open the PR, watch CI. Use when the user approves a plan or asks to ship.
---

# Ship

1. **Build.** Implement the approved plan the simplest way, with tests. If the plan
   turns out wrong, stop and re-plan with the user.
2. **Check.** Run `verify`; if it fails, fix and run it again before reviewing. Once it
   passes, run `code-review`. If the review is clean, go on; otherwise fix what it
   found and start the next round. At most three rounds; a clean first round is the
   only round.
3. **Open the pull request.** Commit (message as `AGENTS.md` describes under Done
   means), push the branch, and run `gh pr create --fill`. Each pull request gets a new
   branch from the latest `main`: after a squash merge, a reused branch's history no
   longer matches `main`, and its next pull request can silently change nothing.
4. **Merge.** `CLAUDE.md` says how pull requests merge; don't merge one yourself. If it
   changes the checks themselves (see Never in `AGENTS.md`), say that it waits for the
   user.
5. **Watch CI** with `gh pr checks --watch`. If it fails, fix and push, at most three
   times; then stop and report what you tried.
