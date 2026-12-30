#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"

if [ -n "${ANDROID_NDK_HOME:-}" ]; then
  NDK_HOME="$ANDROID_NDK_HOME"
elif [ -n "${ANDROID_NDK_ROOT:-}" ]; then
  NDK_HOME="$ANDROID_NDK_ROOT"
elif [ -n "${ANDROID_NDK_LATEST_HOME:-}" ]; then
  NDK_HOME="$ANDROID_NDK_LATEST_HOME"
else
  SDK_ROOT="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Library/Android/sdk}}"
  LATEST_NDK=""
  if [ -d "$SDK_ROOT/ndk" ]; then
    LATEST_NDK="$(ls -1 "$SDK_ROOT/ndk" 2>/dev/null | sort -V | tail -n 1)"
  fi
  if [ -z "$LATEST_NDK" ]; then
    echo "ERROR: No Android NDK found under $SDK_ROOT/ndk. Install NDK or set ANDROID_NDK_HOME." >&2
    exit 1
  fi
  NDK_HOME="$SDK_ROOT/ndk/$LATEST_NDK"
fi
case "$(uname -s)" in
  Darwin) HOST_TAG="darwin-x86_64" ;;
  Linux)  HOST_TAG="linux-x86_64" ;;
  *)
    echo "ERROR: Unsupported host OS for Android NDK build: $(uname -s)" >&2
    exit 1
    ;;
esac
TOOLCHAIN="$NDK_HOME/toolchains/llvm/prebuilt/$HOST_TAG/bin"

if [ ! -d "$TOOLCHAIN" ]; then
  echo "ERROR: Android NDK toolchain not found at $TOOLCHAIN" >&2
  exit 1
fi

export CC_aarch64_linux_android="$TOOLCHAIN/aarch64-linux-android29-clang"
export AR_aarch64_linux_android="$TOOLCHAIN/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$TOOLCHAIN/aarch64-linux-android29-clang"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384"

PROFILE="${VELA_RUST_PROFILE:-release}"
if [ "$PROFILE" = "dev" ]; then
  PROFILE_DIR="debug"
  CARGO_PROFILE_ARGS=()
elif [ "$PROFILE" = "release" ]; then
  PROFILE_DIR="release"
  CARGO_PROFILE_ARGS=(--release)
else
  PROFILE_DIR="$PROFILE"
  CARGO_PROFILE_ARGS=(--profile "$PROFILE")
fi

echo "[vela] Cross-compiling Rust vela-ffi (Android arm64-v8a ${PROFILE}, 16KB page aligned)..."
cargo build --manifest-path "$ROOT/core/Cargo.toml" -p vela-ffi --target aarch64-linux-android "${CARGO_PROFILE_ARGS[@]}"

OUT_DIR="$ROOT/android/app/src/main/jniLibs/arm64-v8a"
mkdir -p "$OUT_DIR"
cp "$ROOT/core/target/aarch64-linux-android/${PROFILE_DIR}/libvela_ffi.so" "$OUT_DIR/libvela_ffi.so"
"$TOOLCHAIN/llvm-strip" --strip-unneeded "$OUT_DIR/libvela_ffi.so" || true
ls -lh "$OUT_DIR/libvela_ffi.so"
