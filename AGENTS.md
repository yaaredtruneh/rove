# How to work in this repository

These rules apply to every project; `CLAUDE.md` adds what is specific to this one.

## The loop

1. **Plan.** For anything bigger than a small fix, agree on a plan with the user first.
2. **Ship.** Once the plan is approved, follow the `ship` skill: implement, `verify`,
   `code-review` (at most two passes), `simplify` (once), `verify` again, open a draft
   pull request.
3. **Merge.** `CLAUDE.md` says whether pull requests merge automatically once CI passes
   or wait for the user. Each review comment starts the loop again.
4. **Learn.** Corrections become tests, checks or lessons (below), so the next loop
   starts better.

Verification is enforced, not requested: a hook runs `scripts/check.sh` whenever an
agent stops and hands failures back, and CI runs it on every pull request. If the same
check still fails after three rounds of fixes, stop and ask: the approach is probably
wrong.

## Checks

Every repository has `scripts/check.sh`, the one command that says whether the tree is
good: format, lint, type check, then tests, cheapest first. `--fast` skips the tests.
`CLAUDE.md` lists any other commands.

## Every change

- Does what was asked, shown by a test or by running it.
- Is the smallest change that does it: no unrelated edits, no speculative options.
- Is idiomatic for its language and plain to read: someone new to the code understands
  it on the first read.
- Comes with a test that fails without it, if it changes behavior; a bug fix starts with
  that failing test. Docs, renames and refactors rely on the existing tests.

## Never

- Weaken a check to make a change pass (a test, a baseline, a lint, a hook) without
  saying so.
- Fix a flaky test with a sleep or a retry; find the cause, or delete it and say why.
- Force-push, merge before CI passes, or use forced cleanups.
- Let a pull request that changes the checks themselves (CI, `scripts/check.sh`,
  baselines, `AGENTS.md`, `CLAUDE.md`, skills, hooks) merge without the user.

## Code

- Comments state constraints the code can't show; never narrate the next line or explain
  how the code came to be.
- Names are plain words, not abbreviations. Test names are sentences about behavior.
- Errors are written for a person: "cannot read ~/Notes", not "stat failed".

## Done means

1. `scripts/check.sh` passed, you ran the change, and you reported what you ran and saw.
2. User-facing docs describe the new behavior.
3. The commit says what changed for the user and ends with `Verified: <what you ran>`.
4. The summary leads with the outcome and says what was not verified.

## Lessons

When the user corrects you, or a check or review catches something this repository
could have warned you about, fix it at the strongest level that fits, in the same
commit: a test or lint, else a hook, else one line under Lessons in `CLAUDE.md` or in
the skill that was wrong. Tell the user what you recorded. Delete lessons a check now
enforces.
