#!/usr/bin/env bash
# Try Rove on the demo home folder, using the code in this checkout.
#   scripts/demo.sh        interactive search
#   scripts/demo.sh eval   score the labeled query suite
set -euo pipefail
cd "$(dirname "$0")/.."

echo "Building Rove (only slow after a code change: up to ~2 minutes)…" >&2
cargo build --release --locked
rove() { "$(cargo metadata --format-version 1 --no-deps |
  python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')/release/rove" \
  --data-dir .rove-demo --threads 4 "$@"; }

# Reuse a model already downloaded for this checkout instead of fetching it again.
if [[ ! -f .rove-demo/model/manifest.json && -f .rove/model/manifest.json ]]; then
  mkdir -p .rove-demo && cp -R .rove/model .rove-demo/
fi

rove index testdata/demo-home

if [[ "${1:-}" == "eval" ]]; then
  rove evaluate --queries testdata/demo-home.queries.json >.rove-demo/eval.json
  echo "Per-query details: .rove-demo/eval.json" >&2
else
  rove
fi
