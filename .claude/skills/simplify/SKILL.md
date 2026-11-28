---
name: simplify
description: Makes a working change smaller and plainer without changing what it does. Code review uses its list; use it directly when asked to simplify code.
---

# Simplify

Read every changed file as a newcomer would and remove what the change doesn't need:

- dead code, unused parameters, and one-use helpers that only add a jump;
- code that duplicates something the repository already has (reuse it);
- comments that narrate the code;
- generality nobody uses: options, traits or layers with a single caller;
- clumsy constructs where the language has a plain, idiomatic one.

Change no behavior: the tests pass unchanged. Touch only files the change touched.
