# Review instructions

## What Important means here

- A wrong result: a file that doesn't match, a wrong excerpt or highlight, a stale
  result for a deleted or changed file.
- Data leaving the machine, or apps and tabs reaching the daemon, the CLI or agents.
- Anything that can corrupt or lose the index, or leave a process running.
- A search or indexing slowdown visible to a person.

Style and naming are Nit at most.

## Always check

- The change is the smallest that does the job: no unrelated edits, no speculative
  options, nothing a reader must study to see why it is there.
- New behavior has a test; search screen changes have a rendered-screen test.
- Errors shown to people say what to do, not what failed internally.
- A refactor's description says `scripts/equivalence.sh` passed.
- No check was weakened to make the change pass: tests, `testdata/demo-home.baseline.json`,
  lints, hooks or this file.

## Keep it quiet

- At most five Nits.
- Skip `testdata/demo-home/` (fixtures) and `Cargo.lock`.
- Every finding names a file and line.
