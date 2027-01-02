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

# Default to arm64-v8a for fast local dev; set VELA_ANDROID_ABIS="arm64-v8a,armeabi-v7a"
# (or "armeabi-v7a") for 32-bit Android builds & releases.
RAW_ABIS="${VELA_ANDROID_ABIS:-arm64-v8a}"
RAW_ABIS="${RAW_ABIS//,/ }"
ABIS=()
for token in $RAW_ABIS; do
  [ -z "$token" ] && continue
  duplicate=0
  for existing in "${ABIS[@]+"${ABIS[@]}"}"; do
    if [ "$existing" = "$token" ]; then
      duplicate=1
      break
    fi
  done
  if [ "$duplicate" = "0" ]; then
    ABIS+=("$token")
  fi
done

if [ "${#ABIS[@]}" -eq 0 ]; then
  echo "ERROR: VELA_ANDROID_ABIS must specify at least one ABI (arm64-v8a, armeabi-v7a)." >&2
  exit 1
fi

build_abi() {
  local abi="$1"
  local rust_target=""
  local clang_bin=""
  local label=""

  case "$abi" in
    arm64-v8a)
      rust_target="aarch64-linux-android"
      clang_bin="$TOOLCHAIN/aarch64-linux-android28-clang"
      label="Android arm64-v8a ${PROFILE}, 16KB page aligned"
      export CC_aarch64_linux_android="$clang_bin"
      export AR_aarch64_linux_android="$TOOLCHAIN/llvm-ar"
      export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$clang_bin"
      export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384"
      ;;
    armeabi-v7a)
      rust_target="armv7-linux-androideabi"
      clang_bin="$TOOLCHAIN/armv7a-linux-androideabi28-clang"
      label="Android armeabi-v7a ${PROFILE}, API 28 32-bit ARM"
      export CC_armv7_linux_androideabi="$clang_bin"
      export AR_armv7_linux_androideabi="$TOOLCHAIN/llvm-ar"
      export CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER="$clang_bin"
      ;;
    *)
      echo "ERROR: Unsupported Android ABI '$abi'. Supported ABIs: arm64-v8a, armeabi-v7a" >&2
      exit 1
      ;;
  esac

  if [ ! -x "$clang_bin" ]; then
    echo "ERROR: Android NDK clang wrapper not found at $clang_bin" >&2
    exit 1
  fi

  echo "[vela] Cross-compiling Rust vela-ffi (${label})..."
  cargo build --manifest-path "$ROOT/core/Cargo.toml" -p vela-ffi --target "$rust_target" "${CARGO_PROFILE_ARGS[@]}"

  local out_dir="$ROOT/android/app/src/main/jniLibs/$abi"
  mkdir -p "$out_dir"
  cp "$ROOT/core/target/${rust_target}/${PROFILE_DIR}/libvela_ffi.so" "$out_dir/libvela_ffi.so"
  "$TOOLCHAIN/llvm-strip" --strip-unneeded "$out_dir/libvela_ffi.so" || true
  ls -lh "$out_dir/libvela_ffi.so"
}

for abi in "${ABIS[@]}"; do
  build_abi "$abi"
done
