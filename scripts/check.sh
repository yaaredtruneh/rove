#!/usr/bin/env bash
# Whether the tree is good, in one command. Modeled on how uv and ruff gate changes.
#
#   scripts/check.sh --fast   format, spelling, docs, line length, lints
#   scripts/check.sh          + every test, dependency advisories/licenses, unused deps
#   scripts/check.sh --full   + the real-model lifecycle test and the search-quality gate
#
# --full needs the embedding model: ROVE_TEST_MODEL, else .rove-demo/model, else the
# installed one. Nothing is downloaded.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -f "$HOME/.cargo/env" ]]; then source "$HOME/.cargo/env"; fi
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
# UTF-8, so the line-length check counts characters rather than bytes.
export LC_ALL=C.UTF-8

level=standard
case "${1:-}" in
  --fast) level=fast ;;
  --full) level=full ;;
  "") ;;
  *) echo "usage: scripts/check.sh [--fast|--full]" >&2; exit 2 ;;
esac

step() { printf '\n\033[1m== %s\033[0m\n' "$1"; }
need() {
  command -v "$1" >/dev/null || {
    echo "missing $1; install the tools with: brew install (macOS) or cargo binstall (Linux)" \
      "cargo-nextest typos-cli cargo-deny cargo-shear" >&2
    exit 1
  }
}
sources() { git ls-files -co --exclude-standard -- 'src/*.rs' 'tests/*.rs' build.rs; }

step "format"
cargo fmt --check

step "spelling"
need typos
typos

step "module docs"
missing=$(sources | while read -r f; do head -1 "$f" | grep -q '^//!' || echo "$f"; done)
if [[ -n "$missing" ]]; then
  echo "every Rust file starts with a //! comment saying what it is for:" >&2
  echo "$missing" >&2
  exit 1
fi

step "line length"
if sources | xargs grep -n '^.\{101,\}$'; then
  echo "lines above are longer than 100 characters" >&2
  exit 1
fi

step "lints"
cargo clippy --release --all-targets --locked -- -D warnings

[[ $level == fast ]] && { echo; echo "fast checks passed"; exit 0; }

step "tests"
need cargo-nextest
cargo nextest run --release --locked
cargo test --release --locked --doc

step "dependencies"
need cargo-deny
need cargo-shear
cargo deny check
cargo shear

[[ $level == standard ]] && { echo; echo "all checks passed"; exit 0; }

model="${ROVE_TEST_MODEL:-}"
for candidate in "$PWD/.rove-demo/model" "$HOME/Library/Application Support/Rove/model" \
  "${XDG_DATA_HOME:-$HOME/.local/share}/rove/model"; do
  [[ -z "$model" && -f "$candidate/manifest.json" ]] && model="$candidate"
done
[[ -n "$model" ]] || { echo "--full needs a model; set ROVE_TEST_MODEL" >&2; exit 1; }
export ROVE_TEST_MODEL="$model"

step "real-model lifecycle"
cargo nextest run --release --locked --run-ignored only

step "search quality"
data=$(mktemp -d)
trap 'target/release/rove --data-dir "$data" stop >/dev/null 2>&1 || true; rm -rf "$data"' EXIT
mkdir -p "$data/model/onnx"
for f in onnx/model.onnx tokenizer.json tokenizer_config.json special_tokens_map.json \
  config.json manifest.json; do
  ln -s "$model/$f" "$data/model/$f"
done
target/release/rove --data-dir "$data" index testdata/demo-home 2>/dev/null
target/release/rove --data-dir "$data" evaluate --queries testdata/demo-home.queries.json \
  >"$data/eval.json"
python3 scripts/quality_gate.py testdata/demo-home.baseline.json "$data/eval.json"

echo; echo "all checks passed, including the real model"
