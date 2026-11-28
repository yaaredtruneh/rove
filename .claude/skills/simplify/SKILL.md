---
name: simplify
description: Makes a finished change smaller and plainer without changing what it does. Use once after implementing and before verifying, on the changed files only.
---

# Simplify

Read every changed file as a newcomer would and remove what the change doesn't need:

- dead code, unused parameters, and one-use helpers that only add a jump;
- code that duplicates something the repository already has (reuse it);
- comments that narrate the code;
- generality nobody uses: options, traits or layers with a single caller;
- clumsy constructs where the language has a plain, idiomatic one.

Change no behavior: the tests pass unchanged. Touch only files the change touched.
