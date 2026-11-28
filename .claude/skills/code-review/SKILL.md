---
name: code-review
description: Reviews the current branch against main with fresh eyes - does it do what was planned, is it correct, is it as simple as it can be. Use after verify passes and before opening a pull request.
---

# Code review

Review in a fresh context: a subagent given only the approved plan, the diff
(`git diff main...HEAD` plus uncommitted changes), `AGENTS.md` and `CLAUDE.md`, so it
doesn't share the author's assumptions. It answers, in order:

1. **Behavior.** Does the change do what the plan asked, no more and no less? Is that
   shown by a test or a run?
2. **Correctness.** Wrong results, unhandled errors and edge cases, races, lost data.
3. **Rules.** Anything under Never in `AGENTS.md` or `CLAUDE.md`.
4. **Simplicity.** Could it be smaller, plainer or more idiomatic? Go through the
   `simplify` skill's list and name the exact cut.

Each finding names a file and line and says what to change. Findings under 1–3, and any
concrete cut under 4, are Important; the rest are Nits, at most five. Problems that
predate the change are marked pre-existing. The author fixes the Important findings and
says why any were dismissed.

On a later round, give the reviewer the earlier findings and review only what changed
since, rather than starting over.
