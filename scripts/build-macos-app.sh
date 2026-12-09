#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MACOS_DIR="$ROOT/macos"
APP_DIR="${VELA_BUILD_APP_DIR:-$MACOS_DIR/build/VelaHost.app}"
VELA_VERSION="${VELA_VERSION:-0.5.0}"
VELA_BUILD_NUMBER="${VELA_BUILD_NUMBER:-5}"
VELA_SKIP_SIGN="${VELA_SKIP_SIGN:-0}"
LIB_PATH="$MACOS_DIR/Sources/CVelaCore/lib/libvela_ffi.a"

if [[ ! -f "$LIB_PATH" ]]; then
    echo "[vela] libvela_ffi.a missing; building Rust vela-ffi first..."
    "$ROOT/scripts/build-rust-macos.sh"
fi

echo "[vela] Building release vela-host binary..."
(cd "$MACOS_DIR" && swift build -c release)

BIN_DIR="$(cd "$MACOS_DIR" && swift build -c release --show-bin-path)"
BIN_PATH="$BIN_DIR/vela-host"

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

if [[ -f "$ROOT/docs/brand/Vela.icns" ]]; then
    cp "$ROOT/docs/brand/Vela.icns" "$APP_DIR/Contents/Resources/Vela.icns"
fi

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
    <string>Vela Host 需要屏幕录制权限以将虚拟副屏实时串流至已配对的 Android 设备。</string>
</dict>
</plist>
EOF

if [[ "$VELA_SKIP_SIGN" == "1" ]]; then
    echo "[vela] Skipping code signing (VELA_SKIP_SIGN=1)."
else
    SIGN_IDENTITY="${VELA_CODESIGN_IDENTITY:--}"
    echo "[vela] Signing $APP_DIR (identity=$SIGN_IDENTITY)..."
    codesign --force --deep --sign "$SIGN_IDENTITY" "$APP_DIR"
fi

echo "[vela] Ready: $APP_DIR"
