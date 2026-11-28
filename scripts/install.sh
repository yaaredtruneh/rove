#!/usr/bin/env bash
# Build Rove from this checkout and install the `rove` binary, like a release install.
#   scripts/install.sh            installs to ~/.cargo/bin
#   PREFIX=/usr/local scripts/install.sh   installs to /usr/local/bin
set -euo pipefail
cd "$(dirname "$0")/.."
bin="${PREFIX:-$HOME/.cargo}/bin"

echo "Building Rove (a first build takes a few minutes; later ones under a minute)…" >&2
CARGO_TARGET_DIR="$PWD/target" cargo build --release --locked
mkdir -p "$bin"
install -m 755 target/release/rove "$bin/rove"
echo "Installed $bin/rove ($(du -h "$bin/rove" | cut -f1 | tr -d ' '), one self-contained binary)." >&2

# A daemon from an older build would keep serving; it restarts itself on the next query.
case ":$PATH:" in
  *":$bin:"*) echo "Run: rove" >&2 ;;
  *) echo "Add $bin to your PATH, then run: rove" >&2 ;;
esac
