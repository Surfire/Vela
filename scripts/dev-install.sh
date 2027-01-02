#!/usr/bin/env bash
# Fast local real-device build & install loop for Vela (macOS Host + Android arm64-v8a).
# Separates 30-90s local device iteration from the full CI/Release pipeline.
set -euo pipefail

SCRIPT_PATH="${BASH_SOURCE[0]}"
ROOT="$(cd "$(dirname "$SCRIPT_PATH")/.." && pwd)"
TARGET=""
SERIAL=""
APP_DIR="/Applications/VelaHost.app"
BUILD_MODE="debug"
FORCE_RUST=0
NO_LAUNCH=0
DRY_RUN=0
RUN_SELF_TEST=0
ADB_BIN="${ADB_BIN:-adb}"
ANDROID_PACKAGE="${VELA_ANDROID_PACKAGE:-app.vela.android}"

usage() {
  cat <<'EOF'
Usage: scripts/dev-install.sh (macos | android | all | --self-test) [OPTIONS]

Fast local build & install loop for real-device iteration without waiting for CI/Release:
  macos     Build VelaHost.app via scripts/build-macos-app.sh (incremental Rust/Swift),
            replace /Applications/VelaHost.app, and relaunch (~15-30s)
  android   Rebuild arm64-v8a Rust JNI only when core/ is newer, build arm64-v8a APK,
            install via `adb install -r`, and launch MainActivity (~30-60s)
  all       Run macos then android

Options:
  --serial <serial>   Target specific Android device serial for adb
  --release           Build release Android APK instead of debug APK
  --force-rust        Force rebuilding Rust FFI even if existing native lib is newer than core/
  --app-dir <path>    Destination macOS .app path (default: /Applications/VelaHost.app)
  --no-launch         Install without launching the app
  --dry-run           Print planned commands without modifying apps or devices
  --self-test         Run fast offline self-test with temporary mock shims
  -h, --help          Show this help message
EOF
}

log_info() {
  printf '[vela-dev] %s\n' "$*"
}

log_err() {
  printf '[vela-dev] ERROR: %s\n' "$*" >&2
}

run_cmd() {
  if [ "$DRY_RUN" = "1" ]; then
    printf '[vela-dev][dry-run]'
    printf ' %q' "$@"
    printf '\n'
  else
    "$@"
  fi
}

parse_args() {
  if [ "$#" -eq 0 ]; then
    usage >&2
    exit 2
  fi
  while [ "$#" -gt 0 ]; do
    case "$1" in
      macos|android|all)
        if [ -n "$TARGET" ]; then
          log_err "Multiple targets specified: '$TARGET' and '$1'"
          exit 2
        fi
        TARGET="$1"
        shift
        ;;
      --serial)
        [ "$#" -ge 2 ] || { log_err "--serial requires a value"; exit 2; }
        SERIAL="$2"
        shift 2
        ;;
      --release)
        BUILD_MODE="release"
        shift
        ;;
      --force-rust)
        FORCE_RUST=1
        shift
        ;;
      --app-dir)
        [ "$#" -ge 2 ] || { log_err "--app-dir requires a value"; exit 2; }
        APP_DIR="$2"
        shift 2
        ;;
      --no-launch)
        NO_LAUNCH=1
        shift
        ;;
      --dry-run)
        DRY_RUN=1
        shift
        ;;
      --self-test)
        RUN_SELF_TEST=1
        shift
        ;;
      -h|--help)
        usage
        exit 0
        ;;
      *)
        log_err "Unknown argument: $1"
        usage >&2
        exit 2
        ;;
    esac
  done

  if [ "$RUN_SELF_TEST" -eq 0 ] && [ -z "$TARGET" ]; then
    log_err "Specify a target: macos, android, all, or --self-test."
    usage >&2
    exit 2
  fi
}

install_macos() {
  if [ "$DRY_RUN" != "1" ] && [ "$(uname -s)" != "Darwin" ]; then
    log_err "macos target requires macOS (Darwin)."
    exit 1
  fi
  local built_app="$ROOT/macos/build/VelaHost.app"
  log_info "Building macOS Host bundle..."
  if [ "$FORCE_RUST" = "1" ]; then
    run_cmd env VELA_FORCE_RUST_REBUILD=1 "$ROOT/scripts/build-macos-app.sh"
  else
    run_cmd "$ROOT/scripts/build-macos-app.sh"
  fi

  if [ "$DRY_RUN" = "1" ]; then
    log_info "[dry-run] Would stop running VelaHost, install $built_app -> $APP_DIR"
  else
    pkill -x VelaHost 2>/dev/null || true
    sleep 0.3
    mkdir -p "$(dirname "$APP_DIR")"
    rm -rf "$APP_DIR"
    /usr/bin/ditto "$built_app" "$APP_DIR"
    /usr/bin/xattr -dr com.apple.quarantine "$APP_DIR" 2>/dev/null || true
  fi

  if [ "$NO_LAUNCH" != "1" ]; then
    log_info "Launching $APP_DIR..."
    run_cmd open "$APP_DIR"
  fi
  log_info "macOS install complete: $APP_DIR"
}

android_rust_needs_rebuild() {
  local so_path="$ROOT/android/app/src/main/jniLibs/arm64-v8a/libvela_ffi.so"
  if [ "$FORCE_RUST" = "1" ] || [ ! -f "$so_path" ]; then
    return 0
  fi
  if [ -n "$(find "$ROOT/core" -path "$ROOT/core/target" -prune -o -type f -newer "$so_path" -print -quit 2>/dev/null || true)" ]; then
    return 0
  fi
  return 1
}

install_android() {
  local adb_args=("$ADB_BIN")
  if [ -n "$SERIAL" ]; then
    adb_args+=(-s "$SERIAL")
  fi

  if android_rust_needs_rebuild; then
    log_info "Building Android arm64-v8a Rust JNI..."
    run_cmd env VELA_ANDROID_ABIS=arm64-v8a CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
      "$ROOT/scripts/build-rust-android.sh"
  else
    log_info "Android arm64-v8a libvela_ffi.so is up-to-date; skipping Rust rebuild."
  fi

  local gradle_task=":app:assembleDebug"
  local apk_path="$ROOT/android/app/build/outputs/apk/debug/app-debug.apk"
  if [ "$BUILD_MODE" = "release" ]; then
    gradle_task=":app:assembleRelease"
    apk_path="$ROOT/android/app/build/outputs/apk/release/app-release.apk"
  fi

  log_info "Assembling Android arm64-v8a APK ($gradle_task)..."
  if [ "$DRY_RUN" = "1" ]; then
    run_cmd bash -c "cd $(printf '%q' "$ROOT/android") && ./gradlew $gradle_task -PVELA_ANDROID_ABI=arm64-v8a"
  else
    (cd "$ROOT/android" && ./gradlew "$gradle_task" -PVELA_ANDROID_ABI=arm64-v8a)
    if [ "$BUILD_MODE" = "release" ] && [ ! -f "$apk_path" ]; then
      apk_path="$ROOT/android/app/build/outputs/apk/release/app-release-unsigned.apk"
    fi
    if [ ! -f "$apk_path" ]; then
      log_err "Expected APK not found at $apk_path"
      exit 1
    fi
  fi

  log_info "Installing $apk_path via adb..."
  run_cmd "${adb_args[@]}" install -r "$apk_path"

  if [ "$NO_LAUNCH" != "1" ]; then
    log_info "Launching ${ANDROID_PACKAGE}/.MainActivity..."
    run_cmd "${adb_args[@]}" shell am start -n "${ANDROID_PACKAGE}/.MainActivity"
  fi
  log_info "Android install complete."
}

run_self_test() {
  local tmp
  tmp="$(mktemp -d "${TMPDIR:-/tmp}/vela-dev-install-test.XXXXXXXX")"
  trap 'rm -rf "${tmp:-}"' RETURN

  # 1. Verify dry-run macOS + Android flows without touching host apps or devices.
  local out_mac out_and
  out_mac="$(bash "$SCRIPT_PATH" macos --dry-run --app-dir "$tmp/VelaHost.app" 2>&1)"
  case "$out_mac" in
    *"build-macos-app.sh"*|*"$tmp/VelaHost.app"*) ;;
    *) log_err "self-test macOS dry-run output unexpected: $out_mac"; return 1 ;;
  esac

  out_and="$(bash "$SCRIPT_PATH" android --dry-run --serial MOCKSER --force-rust 2>&1)"
  case "$out_and" in
    *"VELA_ANDROID_ABIS=arm64-v8a"*"assembleDebug"*"-s MOCKSER install -r"*) ;;
    *) log_err "self-test Android dry-run output unexpected: $out_and"; return 1 ;;
  esac

  # 2. Verify live Android install path against a mock repo + mock adb shim.
  local fake_repo="$tmp/repo"
  mkdir -p "$fake_repo/scripts" "$fake_repo/core" "$fake_repo/android/app/src/main/jniLibs/arm64-v8a" \
           "$fake_repo/android/app/build/outputs/apk/debug" "$tmp/bin"
  cp "$SCRIPT_PATH" "$fake_repo/scripts/dev-install.sh"
  chmod +x "$fake_repo/scripts/dev-install.sh"
  printf 'stub-so\n' > "$fake_repo/android/app/src/main/jniLibs/arm64-v8a/libvela_ffi.so"
  cat > "$fake_repo/scripts/build-rust-android.sh" <<'EOF'
#!/usr/bin/env bash
echo "CALLED_BUILD_RUST_ANDROID abis=${VELA_ANDROID_ABIS:-}" >> "${MOCK_LOG:?}"
EOF
  chmod +x "$fake_repo/scripts/build-rust-android.sh"
  cat > "$fake_repo/android/gradlew" <<'EOF'
#!/usr/bin/env bash
echo "CALLED_GRADLEW $*" >> "${MOCK_LOG:?}"
mkdir -p app/build/outputs/apk/debug
printf 'apk\n' > app/build/outputs/apk/debug/app-debug.apk
EOF
  chmod +x "$fake_repo/android/gradlew"
  cat > "$tmp/bin/adb" <<'EOF'
#!/usr/bin/env bash
echo "CALLED_ADB $*" >> "${MOCK_LOG:?}"
EOF
  chmod +x "$tmp/bin/adb"

  local mock_log="$tmp/mock.log"
  ADB_BIN="$tmp/bin/adb" MOCK_LOG="$mock_log" \
    bash "$fake_repo/scripts/dev-install.sh" android --serial TEST123 >/dev/null
  if grep -q "CALLED_BUILD_RUST_ANDROID" "$mock_log"; then
    log_err "self-test expected Rust rebuild to be skipped when libvela_ffi.so is fresh"
    return 1
  fi
  grep -q "CALLED_GRADLEW :app:assembleDebug -PVELA_ANDROID_ABI=arm64-v8a" "$mock_log"
  grep -q "CALLED_ADB -s TEST123 install -r " "$mock_log"
  grep -q "CALLED_ADB -s TEST123 shell am start -n app.vela.android/.MainActivity" "$mock_log"

  # 3. Verify --force-rust triggers single-ABI arm64-v8a Rust rebuild.
  : > "$mock_log"
  ADB_BIN="$tmp/bin/adb" MOCK_LOG="$mock_log" \
    bash "$fake_repo/scripts/dev-install.sh" android --force-rust --no-launch >/dev/null
  grep -q "CALLED_BUILD_RUST_ANDROID abis=arm64-v8a" "$mock_log"
  if grep -q "am start" "$mock_log"; then
    log_err "self-test expected --no-launch to skip am start"
    return 1
  fi

  log_info "dev-install.sh self-test passed."
}

main() {
  parse_args "$@"
  if [ "$RUN_SELF_TEST" -eq 1 ]; then
    run_self_test
    return 0
  fi
  case "$TARGET" in
    macos) install_macos ;;
    android) install_android ;;
    all)
      install_macos
      install_android
      ;;
  esac
}

main "$@"
