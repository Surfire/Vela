#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"

echo "[vela] Building Rust vela-ffi (macOS arm64 release)..."
cargo build --manifest-path "$ROOT/core/Cargo.toml" -p vela-ffi --release

mkdir -p "$ROOT/macos/Sources/CVelaCore/lib" "$ROOT/macos/Sources/CVelaCore/include"
cp "$ROOT/core/target/release/libvela_ffi.a" "$ROOT/macos/Sources/CVelaCore/lib/libvela_ffi.a"
cp "$ROOT/core/vela-ffi/include/vela_ffi.h" "$ROOT/macos/Sources/CVelaCore/include/vela_ffi.h"
echo "[vela] Ready: macos/Sources/CVelaCore/lib/libvela_ffi.a"
