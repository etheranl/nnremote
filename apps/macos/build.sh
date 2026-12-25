#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
MODE="${1:-debug}"
export MACOSX_DEPLOYMENT_TARGET="14.0"
export NN_CORE_PROFILE="$MODE"

echo "[1/2] Building Rust nn-core staticlib ($MODE)..."
if [ "$MODE" = "release" ]; then
  cargo build --manifest-path "$ROOT_DIR/Cargo.toml" -p nn-core --release
  SWIFT_CFG="release"
else
  cargo build --manifest-path "$ROOT_DIR/Cargo.toml" -p nn-core
  SWIFT_CFG="debug"
fi

echo "[2/2] Building macOS Swift package ($SWIFT_CFG)..."
if [ "$SWIFT_CFG" = "release" ]; then
  swift build --package-path "$ROOT_DIR/apps/macos" -c release -Xswiftc -O -Xlinker -dead_strip
else
  swift build --package-path "$ROOT_DIR/apps/macos" -c debug
fi

echo "Build complete: $ROOT_DIR/apps/macos/.build/$SWIFT_CFG/NNRemote"
