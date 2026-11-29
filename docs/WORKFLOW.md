# Working with agents

How a change goes from an idea to `main`. Agents follow `AGENTS.md` and `CLAUDE.md`;
this page is for the person.

```mermaid
flowchart TD
    plan["1. YOU: plan with the agent (Plan mode)"] -->|approve plan + auto-accept edits| build["2. Agent: implement with tests"]
    build --> verify["3. Agent: verify (scripts/check.sh + run the program)"]
    verify -->|fails: fix| verify
    verify -->|passes| review["4. Fresh reviewer: behavior, correctness, rules, simplicity"]
    review -->|findings: fix, max 3 rounds| verify
    review -->|clean| pr["5. Agent: open PR, turn on auto-merge"]
    pr --> ci["6. CI on macOS and Linux: format, lint, tests, evals"]
    ci -->|fails: a comment mentions you; agent fixes, max 3| ci
    ci -->|passes| merge["7. Merged to main"]
    pr -.->|changes the checks themselves| you["Waits for YOU to merge"]
    review -.->|still failing after 3| ask["Agent stops and asks you"]
    ci -.->|still failing after 3| ask
```

Every loop stops as soon as it is clean: a change that passes the first time goes
straight through.

## Each change

1. Start an agent in Plan mode. Describe what you want; answer its questions until the
   plan says what you mean. Bigger work: ask it to show how it will verify the result.
2. Approve the plan and switch to auto-accept edits (or send it to a cloud agent), so it
   doesn't stop to ask.
3. Wait. The agent runs the `ship` skill and opens a pull request. Cursor notifies you
   when a cloud agent finishes, and if CI fails, a comment on the pull request mentions
   you. GitHub doesn't notify you when the pull request opens or merges: the agent does
   both under your account, and GitHub never notifies you about your own actions.
4. If CI keeps failing or the agent stops to ask, read its last message and decide.
5. Want something different after it merged or while it is open? Comment on the pull
   request with `@cursor` and what to change; that starts the loop again.

## Your part

- Improve the evals: add labeled queries to `testdata/demo-home.queries.json` for
  searches you care about, especially ones Rove gets wrong. Raise
  `testdata/demo-home.baseline.json` when search improves.
- Merge the pull requests that change the checks themselves (CI, `scripts/check.sh`,
  baselines, `AGENTS.md`, `CLAUDE.md`, skills); they never merge on their own. In the
  merge box, delete any `Co-authored-by: Cursor Agent` line, so `main` is yours alone.
- When you correct an agent, it records the lesson; skim those lines in its pull request.

## One-time setup

- [x] Create the GitHub repository and push (`gh repo create`).
- [x] Settings → General: allow auto-merge, squash merges only, delete merged branches.
- [x] Settings → Rules: require the `check --full` (macOS) and `check --full (Linux)`
      statuses on `main` and block force-pushes
      and deletion (public repository, or GitHub Pro for a private one); without it
      auto-merge doesn't wait for CI. Nobody bypasses it, so every change is a pull request.
- [x] Notifications: on the repository page, Watch → All activity; in Settings →
      Notifications, choose email, the GitHub mobile app, or both.
- [x] Connect the repository to Cursor (cloud agents and `@cursor` comments); give the
      Cursor GitHub app only the repositories you set up this way.
- [x] Make Rove build on Linux, where cloud agents run; CI checks both systems.
- [x] Cursor dashboard → Cloud Agents → create the environment for this repository from
      its `.cursor/environment.json`, and wait for the first build to succeed: it runs
      `scripts/cloud-setup.sh` (toolchain, check tools, the model, the demo index).
