#!/usr/bin/env bash
# Package an Android arm64-v8a release APK, update feed JSON, and SHA256SUMS.txt.
set -euo pipefail

if [ "$#" -ne 2 ]; then
    echo "Usage: VELA_KEYSTORE_PATH=... VELA_KEYSTORE_PASSWORD=... VELA_KEY_ALIAS=... VELA_KEY_PASSWORD=... $0 OUTPUT_DIRECTORY RELEASE_NOTES.txt" >&2
    echo "   or: VELA_ALLOW_UNSIGNED=1 $0 OUTPUT_DIRECTORY RELEASE_NOTES.txt" >&2
    exit 2
fi

ALLOW_UNSIGNED="${VELA_ALLOW_UNSIGNED:-0}"
if [ "$ALLOW_UNSIGNED" = "1" ]; then
    unset VELA_KEYSTORE_PATH VELA_KEYSTORE_PASSWORD VELA_KEY_ALIAS VELA_KEY_PASSWORD
fi
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
mkdir -p "$1"
OUT_DIR="$(cd "$1" && pwd -P)"
NOTES_FILE="$(python3 -c 'from pathlib import Path; import sys; print(Path(sys.argv[1]).expanduser().resolve(strict=True))' "$2")"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/vela-android-release.XXXXXXXX")"
trap 'rm -rf "$WORK"' EXIT

# Ensure native Rust JNI library is present before assembling the release APK.
JNI_LIB="$ROOT/android/app/src/main/jniLibs/arm64-v8a/libvela_ffi.so"
if [ ! -f "$JNI_LIB" ]; then
    echo "[vela] libvela_ffi.so missing; building Rust vela-ffi for Android arm64-v8a..."
    "$ROOT/scripts/build-rust-android.sh"
fi

APK_RELEASE_DIR="$ROOT/android/app/build/outputs/apk/release"
APK_SIGNED_GRADLE="$APK_RELEASE_DIR/app-release.apk"
APK_UNSIGNED_GRADLE="$APK_RELEASE_DIR/app-release-unsigned.apk"
TARGET_APK="$WORK/Vela-android-arm64.apk"

if [ "${VELA_SKIP_GRADLE_ASSEMBLE:-0}" = "1" ]; then
    echo "[vela] Reusing pre-assembled Android release APK (VELA_SKIP_GRADLE_ASSEMBLE=1)..."
else
    # Remove any stale release APKs from previous runs so they can never be packaged by mistake.
    rm -f "$APK_RELEASE_DIR"/*.apk

    echo "[vela] Building Android release APK..."
    (
        cd "$ROOT/android"
        VELA_VERSION_NAME="${VELA_VERSION:-${VELA_VERSION_NAME:-}}" \
        VELA_VERSION_CODE="${VELA_VERSION_CODE:-}" \
        ./gradlew :app:assembleRelease -PVELA_STRICT_NATIVE_FRESHNESS=true
    )
fi

find_apksigner() {
    if command -v apksigner >/dev/null 2>&1; then
        command -v apksigner
        return 0
    fi
    for sdk_root in "${ANDROID_HOME:-}" "${ANDROID_SDK_ROOT:-}" "$HOME/Library/Android/sdk" "/usr/local/lib/android/sdk"; do
        if [ -n "$sdk_root" ] && [ -d "$sdk_root/build-tools" ]; then
            local found
            found="$(find "$sdk_root/build-tools" -maxdepth 2 -name apksigner -type f 2>/dev/null | sort -V | tail -n 1 || true)"
            if [ -n "$found" ] && [ -x "$found" ]; then
                echo "$found"
                return 0
            fi
        fi
    done
    return 1
}

SIGN_MODE="unsigned"
if [ "$ALLOW_UNSIGNED" = "1" ]; then
    if [ ! -f "$APK_UNSIGNED_GRADLE" ]; then
        echo "[vela] ERROR: Unsigned release APK not found at $APK_UNSIGNED_GRADLE" >&2
        exit 1
    fi
    cp "$APK_UNSIGNED_GRADLE" "$TARGET_APK"
    SIGN_MODE="unsigned"
elif [ -n "${VELA_KEYSTORE_PATH:-}" ]; then
    : "${VELA_KEYSTORE_PASSWORD:?Set VELA_KEYSTORE_PASSWORD when VELA_KEYSTORE_PATH is set}"
    : "${VELA_KEY_ALIAS:?Set VELA_KEY_ALIAS when VELA_KEYSTORE_PATH is set}"
    : "${VELA_KEY_PASSWORD:?Set VELA_KEY_PASSWORD when VELA_KEYSTORE_PATH is set}"
    SRC_APK="$APK_UNSIGNED_GRADLE"
    [ -f "$SRC_APK" ] || SRC_APK="$APK_SIGNED_GRADLE"
    if [ ! -f "$SRC_APK" ]; then
        echo "[vela] ERROR: Built release APK not found under $APK_RELEASE_DIR" >&2
        exit 1
    fi
    APKSIGNER="$(find_apksigner || true)"
    if [ -z "$APKSIGNER" ]; then
        echo "[vela] ERROR: apksigner not found in PATH or Android SDK build-tools" >&2
        exit 1
    fi
    echo "[vela] Signing release APK with apksigner..."
    "$APKSIGNER" sign \
        --ks "$VELA_KEYSTORE_PATH" \
        --ks-pass env:VELA_KEYSTORE_PASSWORD \
        --ks-key-alias "$VELA_KEY_ALIAS" \
        --key-pass env:VELA_KEY_PASSWORD \
        --out "$TARGET_APK" \
        "$SRC_APK"
    "$APKSIGNER" verify --verbose "$TARGET_APK" >/dev/null
    SIGN_MODE="signed"
elif [ -f "$APK_SIGNED_GRADLE" ]; then
    APKSIGNER="$(find_apksigner || true)"
    if [ -z "$APKSIGNER" ]; then
        echo "[vela] ERROR: apksigner not found in PATH or Android SDK build-tools to verify Gradle-signed APK" >&2
        exit 1
    fi
    cp "$APK_SIGNED_GRADLE" "$TARGET_APK"
    "$APKSIGNER" verify --verbose "$TARGET_APK" >/dev/null
    SIGN_MODE="signed"
else
    echo "[vela] ERROR: No signed APK found. Set VELA_KEYSTORE_PATH/VELA_KEYSTORE_PASSWORD/VELA_KEY_ALIAS/VELA_KEY_PASSWORD or VELA_ALLOW_UNSIGNED=1." >&2
    exit 1
fi

python3 - "$ROOT/android/app/build.gradle.kts" "$WORK" "$NOTES_FILE" <<'PY'
import hashlib
import json
import os
from pathlib import Path
import re
import sys

gradle_path, work, notes_path = map(Path, sys.argv[1:])
gradle_text = gradle_path.read_text(encoding='utf-8')

ver_match = re.search(r'\bversionName\s*=\s*"([^"]+)"', gradle_text)
code_match = re.search(r'\bversionCode\s*=\s*(\d+)', gradle_text)
min_sdk_match = re.search(r'\bminSdk\s*=\s*(\d+)', gradle_text)

version = os.environ.get('VELA_VERSION') or (ver_match.group(1) if ver_match else '0.1.0')
version_code = int(os.environ.get('VELA_VERSION_CODE') or (code_match.group(1) if code_match else '1'))
min_sdk = int(min_sdk_match.group(1)) if min_sdk_match else 28

apk_path = work / 'Vela-android-arm64.apk'
digest = hashlib.sha256()
with apk_path.open('rb') as stream:
    for block in iter(lambda: stream.read(1 << 20), b''):
        digest.update(block)

manifest = {
    'version': version,
    'version_code': version_code,
    'sha256': digest.hexdigest(),
    'url': f'https://github.com/Surfire/Vela/releases/download/v{version}/{apk_path.name}',
    'notes': notes_path.read_text(encoding='utf-8').strip(),
    'min_sdk': min_sdk,
}
(work / 'vela-update-android.json').write_text(
    json.dumps(manifest, ensure_ascii=False, indent=2) + '\n',
    encoding='utf-8',
)
print(f'{apk_path.name} SHA-256: {manifest["sha256"]}')
PY

ASSETS=(Vela-android-arm64.apk vela-update-android.json)
(
    cd "$WORK"
    if command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "${ASSETS[@]}" > SHA256SUMS.txt
        shasum -a 256 -c SHA256SUMS.txt
    else
        sha256sum "${ASSETS[@]}" > SHA256SUMS.txt
        sha256sum -c SHA256SUMS.txt
    fi
)

for asset in "${ASSETS[@]}" SHA256SUMS.txt; do
    mv -f "$WORK/$asset" "$OUT_DIR/$asset"
done
printf 'Android release assets (%s): %s\n' "$SIGN_MODE" "$OUT_DIR"
