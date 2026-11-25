#!/usr/bin/env bash
# Try Rove on the demo home folder.
#   scripts/demo.sh        interactive search (TUI)
#   scripts/demo.sh eval   score the labeled query suite
set -euo pipefail
cd "$(dirname "$0")/.."

cargo build --release --locked --quiet
BIN="$(cargo metadata --format-version 1 --no-deps |
  python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')/release/rove"
DATA=.rove-demo
mkdir -p "$DATA"

if [[ ! -f "$DATA/model/manifest.json" ]]; then
  if [[ -f .rove/model/manifest.json ]]; then
    cp -R .rove/model "$DATA/"
  else
    "$BIN" --data-dir "$DATA" model fetch
  fi
fi

echo "Indexing testdata/demo-home…" >&2
"$BIN" --data-dir "$DATA" --threads 4 index testdata/demo-home 2>"$DATA/index.log" ||
  { cat "$DATA/index.log" >&2; exit 1; }

if [[ "${1:-}" == "eval" ]]; then
  "$BIN" --data-dir "$DATA" --threads 4 evaluate --queries testdata/demo-home.queries.json >"$DATA/eval.json"
  echo "Per-query details: $DATA/eval.json" >&2
  exit 0
fi

"$BIN" --data-dir "$DATA" --threads 4 daemon 2>"$DATA/daemon.log" &
DAEMON=$!
trap 'kill $DAEMON 2>/dev/null || true' EXIT
for _ in $(seq 100); do
  grep -q "Rove ready" "$DATA/daemon.log" 2>/dev/null && break
  kill -0 $DAEMON 2>/dev/null || { cat "$DATA/daemon.log" >&2; exit 1; }
  sleep 0.1
done
"$BIN" --data-dir "$DATA" tui
