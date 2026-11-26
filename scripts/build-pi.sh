#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export PKG_CONFIG_ALLOW_CROSS=1
export PKG_CONFIG_PATH=/usr/lib/aarch64-linux-gnu/pkgconfig
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/camwall-target}"
cargo build --release --target aarch64-unknown-linux-gnu "$@"
