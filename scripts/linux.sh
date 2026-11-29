#!/usr/bin/env bash
# scripts/check.sh in a Linux container, for changes to what differs by OS
# (src/platform.rs). Needs Docker running. Arguments go to check.sh; --full needs the
# model and is left to CI. Tools stay in a Docker volume, build output in target-linux/.
set -euo pipefail
cd "$(dirname "$0")/.."
docker info >/dev/null 2>&1 || { echo "Docker is not running; start Docker Desktop" >&2; exit 1; }
binstall=https://raw.githubusercontent.com/cargo-bins/cargo-binstall/v1.29.0/install-from-binstall-release.sh
# UTF-8, so the line-length check counts characters rather than bytes.
exec docker run --rm -v "$PWD":/work -w /work -v rove-linux-cargo:/usr/local/cargo \
  -e CARGO_TARGET_DIR=/work/target-linux -e LC_ALL=C.UTF-8 -e BINSTALL="$binstall" \
  -e BINSTALL_VERSION=1.29.0 \
  rust:1 bash -c '
    set -euo pipefail
    git config --global --add safe.directory /work
    rustup component add clippy rustfmt
    command -v cargo-binstall >/dev/null || curl -LsSf "$BINSTALL" | bash
    cargo binstall -y --locked cargo-nextest typos-cli cargo-deny cargo-shear
    scripts/check.sh "$@"' linux "$@"
