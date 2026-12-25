#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MACOS_DIR="$ROOT/macos"
APP_DIR="${VELA_BUILD_APP_DIR:-$MACOS_DIR/build/VelaHost.app}"
_VELA_VERSION_EXPLICIT="${VELA_VERSION+1}"
VELA_VERSION="${VELA_VERSION:-0.8.5}"
VELA_BUILD_NUMBER="${VELA_BUILD_NUMBER:-51}"
if [[ -z "$_VELA_VERSION_EXPLICIT" ]] && command -v git >/dev/null 2>&1; then
    if _GIT_EXACT_TAG="$(git -C "$ROOT" describe --tags --exact-match 2>/dev/null)" && [[ "$_GIT_EXACT_TAG" == v* ]]; then
        VELA_VERSION="${_GIT_EXACT_TAG#v}"
    fi
fi
VELA_SKIP_SIGN="${VELA_SKIP_SIGN:-0}"
LIB_PATH="$MACOS_DIR/Sources/CVelaCore/lib/libvela_ffi.a"
HDR_PATH="$MACOS_DIR/Sources/CVelaCore/include/vela_ffi.h"
VELA_CLI_BIN="$ROOT/core/target/release/vela"

needs_rust_rebuild=0
if [[ "${VELA_FORCE_RUST_REBUILD:-0}" == "1" ]]; then
    needs_rust_rebuild=1
elif [[ ! -f "$LIB_PATH" || ! -f "$HDR_PATH" || ! -x "$VELA_CLI_BIN" ]]; then
    needs_rust_rebuild=1
elif [[ -n "$(find "$ROOT/core" -path "$ROOT/core/target" -prune -o -type f -newer "$LIB_PATH" -print -quit 2>/dev/null || true)" ]]; then
    needs_rust_rebuild=1
elif [[ -n "$(find "$ROOT/core" -path "$ROOT/core/target" -prune -o -type f -newer "$VELA_CLI_BIN" -print -quit 2>/dev/null || true)" ]]; then
    needs_rust_rebuild=1
fi

if [[ "$needs_rust_rebuild" == "1" ]]; then
    echo "[vela] Building Rust vela-ffi + vela CLI (stale, missing, or VELA_FORCE_RUST_REBUILD=1)..."
    "$ROOT/scripts/build-rust-macos.sh"
fi

if [[ ! -x "$VELA_CLI_BIN" ]]; then
    echo "[vela] ERROR: Expected bundled vela CLI binary not found at $VELA_CLI_BIN" >&2
    exit 1
fi

BIN_DIR="$(cd "$MACOS_DIR" && swift build -c release --show-bin-path)"
BIN_PATH="$BIN_DIR/vela-host"
if [[ -f "$BIN_PATH" && -f "$LIB_PATH" && "$LIB_PATH" -nt "$BIN_PATH" ]]; then
    echo "[vela] Static libvela_ffi.a is newer than $BIN_PATH; removing stale binary to force relink..."
    rm -f "$BIN_PATH"
fi

echo "[vela] Building release vela-host binary..."
(cd "$MACOS_DIR" && swift build -c release)

if [[ ! -x "$BIN_PATH" ]]; then
    echo "[vela] ERROR: Expected release binary not found at $BIN_PATH" >&2
    exit 1
fi

echo "[vela] Assembling $APP_DIR (version=$VELA_VERSION, build=$VELA_BUILD_NUMBER)..."
mkdir -p "$(dirname "$APP_DIR")"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "$BIN_PATH" "$APP_DIR/Contents/MacOS/VelaHost"
chmod +x "$APP_DIR/Contents/MacOS/VelaHost"
cp "$VELA_CLI_BIN" "$APP_DIR/Contents/MacOS/vela"
chmod +x "$APP_DIR/Contents/MacOS/vela"

if [[ -f "$ROOT/docs/brand/Vela.icns" ]]; then
    cp "$ROOT/docs/brand/Vela.icns" "$APP_DIR/Contents/Resources/Vela.icns"
fi

shopt -s nullglob
for res_bundle in "$BIN_DIR"/*.bundle; do
    cp -R "$res_bundle" "$APP_DIR/Contents/Resources/"
done
shopt -u nullglob

mkdir -p "$APP_DIR/Contents/Resources/en.lproj" "$APP_DIR/Contents/Resources/zh-Hans.lproj"
cat > "$APP_DIR/Contents/Resources/en.lproj/InfoPlist.strings" <<'EOF'
"NSScreenCaptureUsageDescription" = "Vela Host needs Screen Recording permission to stream a virtual display in real time to your paired Android device.";
"NSMicrophoneUsageDescription" = "Vela Live voice assistant needs Microphone permission for real-time voice conversations and barge-in with AI.";
EOF

cat > "$APP_DIR/Contents/Resources/zh-Hans.lproj/InfoPlist.strings" <<'EOF'
"NSScreenCaptureUsageDescription" = "Vela Host 需要屏幕录制权限以将虚拟副屏实时串流至已配对的 Android 设备。";
"NSMicrophoneUsageDescription" = "Vela Live 语音助手需要麦克风权限以支持与 AI 进行实时语音对话和随时语音打断。";
EOF

mkdir -p "$APP_DIR/Contents/Resources/Licenses"
for lic_file in LICENSE LICENSE-MIT THIRD_PARTY.md SOURCE.md; do
    if [[ ! -s "$ROOT/$lic_file" ]]; then
        echo "[vela] ERROR: Required license/source file missing or empty: $ROOT/$lic_file" >&2
        exit 1
    fi
    cp "$ROOT/$lic_file" "$APP_DIR/Contents/Resources/Licenses/$lic_file"
done

cat > "$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>Vela Host</string>
    <key>CFBundleExecutable</key>
    <string>VelaHost</string>
    <key>CFBundleIconFile</key>
    <string>Vela</string>
    <key>CFBundleIdentifier</key>
    <string>app.vela.host</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>Vela Host</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${VELA_VERSION}</string>
    <key>CFBundleVersion</key>
    <string>${VELA_BUILD_NUMBER}</string>
    <key>LSMinimumSystemVersion</key>
    <string>15.0</string>
    <key>LSUIElement</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSScreenCaptureUsageDescription</key>
    <string>Vela Host needs Screen Recording permission to stream a virtual display in real time to your paired Android device.</string>
    <key>NSMicrophoneUsageDescription</key>
    <string>Vela Live voice assistant needs Microphone permission for real-time voice conversations and barge-in with AI.</string>
</dict>
</plist>
EOF

if [[ "$VELA_SKIP_SIGN" == "1" ]]; then
    echo "[vela] Skipping code signing (VELA_SKIP_SIGN=1)."
else
    LOGIN_KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"
    DEFAULT_LOCAL_IDENTITY="Vela Local Code Signing"
    if [[ -n "${VELA_CODESIGN_IDENTITY:-}" ]]; then
        SIGN_IDENTITY="$VELA_CODESIGN_IDENTITY"
    elif [[ -f "$LOGIN_KEYCHAIN" ]] && /usr/bin/security find-identity -p codesigning "$LOGIN_KEYCHAIN" 2>/dev/null | grep -Fq "\"$DEFAULT_LOCAL_IDENTITY\""; then
        SIGN_IDENTITY="$DEFAULT_LOCAL_IDENTITY"
    else
        SIGN_IDENTITY="-"
    fi
    echo "[vela] Signing $APP_DIR (identity=$SIGN_IDENTITY)..."
    /usr/bin/xattr -dr com.apple.quarantine "$APP_DIR" 2>/dev/null || true
    shopt -s nullglob
    for res_bundle in "$APP_DIR/Contents/Resources"/*.bundle; do
        /usr/bin/codesign --force --sign "$SIGN_IDENTITY" --timestamp=none "$res_bundle"
    done
    shopt -u nullglob
    /usr/bin/codesign --force --sign "$SIGN_IDENTITY" --timestamp=none --identifier "app.vela.cli" "$APP_DIR/Contents/MacOS/vela"
    /usr/bin/codesign --force --sign "$SIGN_IDENTITY" --timestamp=none --identifier "app.vela.host" "$APP_DIR"
    /usr/bin/codesign --verify --deep --strict --all-architectures "$APP_DIR"
fi

echo "[vela] Ready: $APP_DIR"
