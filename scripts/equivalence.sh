#!/usr/bin/env bash
# Proves a change left indexing and search untouched: builds BASE (default HEAD) in a
# temporary worktree, indexes testdata/demo-home with it and with this checkout, then
# compares every passage and vector, and every labeled query in all four modes.
#
#   scripts/equivalence.sh [BASE]
#
# Run it for refactors, which must change nothing. A change meant to alter results
# should fail here and pass the quality gate (scripts/check.sh --full) instead.
set -euo pipefail
cd "$(dirname "$0")/.."
source "$HOME/.cargo/env" 2>/dev/null || true

base=${1:-HEAD}
model="${ROVE_TEST_MODEL:-$PWD/.rove-demo/model}"
[[ -f "$model/manifest.json" ]] || { echo "needs a model; set ROVE_TEST_MODEL" >&2; exit 1; }

work=$(mktemp -d)
tree="$PWD/target-equivalence/src"
cleanup() {
  for side in base new; do
    [[ -x "$work/$side.rove" ]] && "$work/$side.rove" --data-dir "$work/$side" stop \
      >/dev/null 2>&1 || true
  done
  [[ -d "$tree" ]] && git worktree remove "$tree" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

echo "building $base and this checkout (2 jobs, to leave memory for everything else)" >&2
rm -rf "$tree"
git worktree add --detach "$tree" "$base" >/dev/null
CARGO_TARGET_DIR="$PWD/target-equivalence/target" cargo build -j 2 --release --locked \
  --manifest-path "$tree/Cargo.toml"
cp "$PWD/target-equivalence/target/release/rove" "$work/base.rove"
CARGO_TARGET_DIR="$PWD/target" cargo build -j 2 --release --locked
cp target/release/rove "$work/new.rove"

for side in base new; do
  mkdir -p "$work/$side/model/onnx"
  for f in onnx/model.onnx tokenizer.json tokenizer_config.json special_tokens_map.json \
    config.json manifest.json; do
    ln -s "$model/$f" "$work/$side/model/$f"
  done
  "$work/$side.rove" --data-dir "$work/$side" --threads 2 index testdata/demo-home \
    2>/dev/null
done

python3 - "$work" testdata/demo-home.queries.json <<'EOF'
import json, sqlite3, subprocess, sys
work, queries = sys.argv[1], json.load(open(sys.argv[2]))["queries"]

def passages(side):
    db = sqlite3.connect(f"file:{work}/{side}/index.sqlite3?mode=ro", uri=True)
    return db.execute(
        "SELECT f.path, f.hash, f.body, c.start, c.end, hex(c.vector) FROM chunks c "
        "JOIN files f ON c.file_id = f.id ORDER BY f.path, c.start").fetchall()

def results(side, query, mode):
    out = subprocess.run(
        [f"{work}/{side}.rove", "--data-dir", f"{work}/{side}", "--json", "--mode", mode, query],
        capture_output=True, check=True).stdout
    return json.loads(out)["results"]

failures = []
base, new = passages("base"), passages("new")
if base != new:
    failures.append(f"index differs: {len(base)} passages before, {len(new)} after")
compared = 0
for q in queries:
    for mode in ["hybrid", "name", "text", "semantic"]:
        compared += 1
        if results("base", q["query"], mode) != results("new", q["query"], mode):
            failures.append(f"{mode} results differ for {q['query']!r}")
for f in failures:
    print(f, file=sys.stderr)
if failures:
    sys.exit(1)
print(f"identical: {len(new)} passages and {compared} searches", file=sys.stderr)
EOF
