---
name: code-review
description: Reviews the current branch against main for bugs with fresh eyes. Use after implementing and before opening a pull request.
---

# Code review

Review in a fresh context: a subagent given only the diff (`git diff main...HEAD` plus
uncommitted changes), `AGENTS.md` and `CLAUDE.md`, so it doesn't share the author's
assumptions. It looks for, in order:

1. Correctness: wrong results, unhandled errors and edge cases, races, lost data.
2. Rule breaks: anything under Never in `AGENTS.md` or `CLAUDE.md`.
3. Missing tests: behavior that changed without a test that fails without the change.

Each finding names a file and line, says what goes wrong and when, and is marked
Important or Nit; at most five Nits. Problems that predate the change are marked
pre-existing. The author fixes the Important findings and says why any were dismissed.

On a later round, give the reviewer the earlier findings and review only what changed
since, rather than starting over.
