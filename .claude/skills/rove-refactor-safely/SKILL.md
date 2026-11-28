---
name: rove-refactor-safely
description: Restructures Rove code (splitting modules, renaming, moving functions, simplifying) and proves the index and search results are unchanged. Use when refactoring, cleaning up, splitting files, or making any change that should not alter behavior.
---

# Refactoring Rove safely

A refactor must change nothing a person or agent can observe. Prove it; don't argue it.

## Workflow

```
- [ ] 1. Commit or stash unrelated work, so the base is clear
- [ ] 2. Make the change in small steps; `scripts/check.sh --fast` after each
- [ ] 3. `scripts/check.sh` (all tests)
- [ ] 4. `scripts/equivalence.sh` (compares with HEAD; pass a commit to compare with it)
- [ ] 5. Commit; say "output verified identical to <commit>" in the message
```

`scripts/equivalence.sh` builds the base in a temporary worktree, indexes
`testdata/demo-home` with both builds, and compares every passage, hash and vector, then
all 80 labeled queries in all four modes (320 searches). It prints
`identical: N passages and 320 searches` or each difference, and exits 1 on any.

It takes about 5 minutes and most of the machine: run nothing else heavy alongside.

## When it fails

- Read the first difference. A changed passage count means chunking or extraction moved;
  a changed result with equal passages means ranking moved.
- Fix the refactor until it passes. If the difference is a deliberate improvement, this
  is no longer a refactor: split it into its own commit, run `scripts/check.sh --full`
  (the quality gate), and describe the behavior change.

## Shape of a good refactor in this codebase

- One concern per module; `src/lib.rs` keeps the crate map current.
- Functions under 60 lines and files that read top-down: public entry points first,
  helpers after, tests last.
- Tests move with the code they test.
