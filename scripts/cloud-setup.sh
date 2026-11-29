#!/usr/bin/env bash
# Prepares a Cursor cloud agent's Linux machine; `.cursor/environment.json` runs it for
# every build, before any agent starts. Installs what `scripts/check.sh --full` needs,
# builds Rove and indexes the demo folder. Safe to rerun: each step skips what is done.
set -euo pipefail
cd "$(dirname "$0")/.."
(source /etc/os-release && echo "Preparing Rove on $PRETTY_NAME")

packages=(build-essential pkg-config libssl-dev python3 curl git)
missing=()
for package in "${packages[@]}"; do
  dpkg -s "$package" >/dev/null 2>&1 || missing+=("$package")
done
if ((${#missing[@]})); then
  # -n: fail at once rather than wait for a password nobody will type.
  sudo=$( ((EUID == 0)) || echo "sudo -n")
  $sudo apt-get update -qq
  $sudo env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq "${missing[@]}"
fi

if ! command -v rustup >/dev/null; then
  curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
fi
if [[ -f "$HOME/.cargo/env" ]]; then source "$HOME/.cargo/env"; fi
rustup toolchain install stable --profile minimal --component clippy,rustfmt
rustup default stable

binstall=https://raw.githubusercontent.com/cargo-bins/cargo-binstall/v1.29.0/install-from-binstall-release.sh
command -v cargo-binstall >/dev/null || curl -LsSf "$binstall" | BINSTALL_VERSION=1.29.0 bash
cargo binstall -y --locked cargo-nextest typos-cli cargo-deny cargo-shear
command -v uv >/dev/null || curl -LsSf https://astral.sh/uv/0.13.10/install.sh | sh

CARGO_TARGET_DIR="$PWD/target" cargo build --release --locked
# Downloads the model into .rove-demo/model first, where `check.sh --full` finds it.
target/release/rove --data-dir .rove-demo index testdata/demo-home
