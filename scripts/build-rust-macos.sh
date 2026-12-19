#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
export MACOSX_DEPLOYMENT_TARGET=15.0
# Avoid macOS ld/strip LINKEDIT misalignment in proc-macro dylibs during release builds.
export CARGO_PROFILE_RELEASE_STRIP=none

echo "[vela] Building Rust vela-ffi + vela CLI (macOS arm64 release)..."
cargo build --manifest-path "$ROOT/core/Cargo.toml" -p vela-ffi -p vela-cli --release

mkdir -p "$ROOT/macos/Sources/CVelaCore/lib" "$ROOT/macos/Sources/CVelaCore/include"
cp "$ROOT/core/target/release/libvela_ffi.a" "$ROOT/macos/Sources/CVelaCore/lib/libvela_ffi.a"
cp "$ROOT/core/vela-ffi/include/vela_ffi.h" "$ROOT/macos/Sources/CVelaCore/include/vela_ffi.h"
echo "[vela] Ready: macos/Sources/CVelaCore/lib/libvela_ffi.a + core/target/release/vela"
