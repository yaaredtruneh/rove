#!/usr/bin/env bash
# When an agent finishes (Claude Code or Cursor), runs the fast checks on its changes and
# hands any failure back as its next instruction. Gives up after three failing rounds so
# a stuck agent stops and asks the person instead.
set -uo pipefail
cd "${CLAUDE_PROJECT_DIR:-$(git rev-parse --show-toplevel)}"
input=$(cat)
allow() { echo '{}'; exit 0; }

[[ $(jq -r '.status // "completed"' <<<"$input") == completed ]] || allow

paths=(src tests build.rs Cargo.toml Cargo.lock scripts)
[[ -n $(git status --porcelain -- "${paths[@]}") ]] || allow

state=target/agent-stop
mkdir -p "$state"
tree=$({
  git diff HEAD -- "${paths[@]}"
  git ls-files -o --exclude-standard -- "${paths[@]}" | xargs cat 2>/dev/null
} | shasum | cut -d' ' -f1)
[[ $(cat "$state/passed" 2>/dev/null) == "$tree" ]] && allow

if output=$(scripts/check.sh --fast 2>&1); then
  echo "$tree" >"$state/passed"
  rm -f "$state/failures"
  allow
fi

failures=$(($(cat "$state/failures" 2>/dev/null || echo 0) + 1))
if ((failures > 3)); then
  rm -f "$state/failures"
  allow
fi
echo "$failures" >"$state/failures"

reason="scripts/check.sh --fast failed (round $failures of 3):
$(tail -40 <<<"$output" | sed $'s/\033\\[[0-9;]*m//g')

Fix the cause, not the check. If this repository could have warned you, record the lesson
as AGENTS.md describes under Lessons."
jq -n --arg reason "$reason" '{decision: "block", reason: $reason}'
