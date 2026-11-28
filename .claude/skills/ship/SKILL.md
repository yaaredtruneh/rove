---
name: ship
description: Takes an approved plan to a merged pull request - implement, simplify, one verify-and-review loop, open the PR, watch CI. Use when the user approves a plan or asks to ship.
---

# Ship

1. **Build.** Implement the approved plan the simplest way, then run the `simplify`
   skill once on the changed files. If the plan turns out wrong, stop and re-plan with
   the user.
2. **Check.** Run `verify`; if it fails, fix and run it again before reviewing. Once it
   passes, run `code-review`. If the review is clean, go on; otherwise fix what it
   found and start the next round. At most three rounds; a clean first round is the
   only round.
3. **Open the pull request.** Commit (message as `AGENTS.md` describes under Done
   means), push the branch, and run `gh pr create --fill`, ending the description with
   `cc @<owner>` (`gh repo view --json owner -q .owner.login`) so the user is notified
   when it opens, fails or merges. If `CLAUDE.md` says pull
   requests merge automatically, run `gh pr merge --auto --squash`, unless the pull
   request changes the checks themselves (see Never in `AGENTS.md`); then leave it for
   the user and say so.
4. **Watch CI** with `gh pr checks --watch`. If it fails, fix and push, at most three
   times; then stop and report what you tried.
