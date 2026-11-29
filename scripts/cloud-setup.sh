#!/usr/bin/env bash
# Prepares a Cursor cloud agent's Linux machine; `.cursor/environment.json` runs it for
# every build, before any agent starts. Installs what `scripts/check.sh --full` needs,
# builds Rove and indexes the demo folder. Safe to rerun: each step skips what is done.
set -euo pipefail
cd "$(dirname "$0")/.."

packages=(build-essential pkg-config libssl-dev python3 curl git)
missing=()
for package in "${packages[@]}"; do
  dpkg -s "$package" >/dev/null 2>&1 || missing+=("$package")
done
if ((${#missing[@]})); then
  sudo=$( ((EUID == 0)) || echo sudo)
  $sudo apt-get update -qq
  $sudo apt-get install -y -qq "${missing[@]}"
fi

if ! command -v rustup >/dev/null; then
  curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal
fi
source "$HOME/.cargo/env"
rustup component add clippy rustfmt

binstall=https://raw.githubusercontent.com/cargo-bins/cargo-binstall/v1.29.0/install-from-binstall-release.sh
command -v cargo-binstall >/dev/null || curl -LsSf "$binstall" | BINSTALL_VERSION=1.29.0 bash
cargo binstall -y --locked cargo-nextest typos-cli cargo-deny cargo-shear
command -v uv >/dev/null || curl -LsSf https://astral.sh/uv/install.sh | sh

cargo build --release --locked
rove() { target/release/rove --data-dir .rove-demo "$@"; }
[[ -f .rove-demo/model/manifest.json ]] || rove model fetch
rove index testdata/demo-home
