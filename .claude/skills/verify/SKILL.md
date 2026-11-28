---
name: verify
description: Proves a change works by running the checks and then the program itself, and reports the evidence. Use before code review, before opening a pull request, and whenever asked whether something works.
---

# Verify

1. Run `scripts/check.sh`, plus any extra checks `CLAUDE.md` lists for what you changed.
2. Run the program the way a person would, with the commands in `CLAUDE.md`, on inputs
   that exercise the change, including one that should fail or find nothing.
3. Report the commands you ran and what you saw, and what you could not verify and why.
   Never report success without that evidence.
