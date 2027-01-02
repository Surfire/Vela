#!/usr/bin/env bash
# Package Android release APK(s) (arm64-v8a + optional armeabi-v7a), update feed JSON, and SHA256SUMS.txt.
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

ARM64_JNI_LIB="$ROOT/android/app/src/main/jniLibs/arm64-v8a/libvela_ffi.so"
ARMV7_JNI_LIB="$ROOT/android/app/src/main/jniLibs/armeabi-v7a/libvela_ffi.so"

if [ -n "${VELA_INCLUDE_ARMV7:-}" ]; then
    INCLUDE_ARMV7="$VELA_INCLUDE_ARMV7"
elif [ -f "$ARMV7_JNI_LIB" ]; then
    INCLUDE_ARMV7=1
else
    INCLUDE_ARMV7=0
fi

# Ensure native Rust JNI library is present before assembling each release APK.
if [ ! -f "$ARM64_JNI_LIB" ]; then
    echo "[vela] arm64-v8a libvela_ffi.so missing; building Rust vela-ffi for Android arm64-v8a..."
    VELA_ANDROID_ABIS=arm64-v8a "$ROOT/scripts/build-rust-android.sh"
fi
if [ "$INCLUDE_ARMV7" = "1" ] && [ ! -f "$ARMV7_JNI_LIB" ]; then
    echo "[vela] armeabi-v7a libvela_ffi.so missing; building Rust vela-ffi for Android armeabi-v7a..."
    VELA_ANDROID_ABIS=armeabi-v7a "$ROOT/scripts/build-rust-android.sh"
fi

APK_RELEASE_DIR="$ROOT/android/app/build/outputs/apk/release"
APK_SIGNED_GRADLE="$APK_RELEASE_DIR/app-release.apk"
APK_UNSIGNED_GRADLE="$APK_RELEASE_DIR/app-release-unsigned.apk"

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
finalize_apk() {
    local abi="$1"
    local target_apk="$2"
    if [ "$ALLOW_UNSIGNED" = "1" ]; then
        if [ ! -f "$APK_UNSIGNED_GRADLE" ]; then
            echo "[vela] ERROR: Unsigned release APK (${abi}) not found at $APK_UNSIGNED_GRADLE" >&2
            exit 1
        fi
        cp "$APK_UNSIGNED_GRADLE" "$target_apk"
        SIGN_MODE="unsigned"
    elif [ -n "${VELA_KEYSTORE_PATH:-}" ]; then
        : "${VELA_KEYSTORE_PASSWORD:?Set VELA_KEYSTORE_PASSWORD when VELA_KEYSTORE_PATH is set}"
        : "${VELA_KEY_ALIAS:?Set VELA_KEY_ALIAS when VELA_KEYSTORE_PATH is set}"
        : "${VELA_KEY_PASSWORD:?Set VELA_KEY_PASSWORD when VELA_KEYSTORE_PATH is set}"
        local src_apk="$APK_UNSIGNED_GRADLE"
        [ -f "$src_apk" ] || src_apk="$APK_SIGNED_GRADLE"
        if [ ! -f "$src_apk" ]; then
            echo "[vela] ERROR: Built release APK (${abi}) not found under $APK_RELEASE_DIR" >&2
            exit 1
        fi
        local apksigner_bin
        apksigner_bin="$(find_apksigner || true)"
        if [ -z "$apksigner_bin" ]; then
            echo "[vela] ERROR: apksigner not found in PATH or Android SDK build-tools" >&2
            exit 1
        fi
        echo "[vela] Signing release APK (${abi}) with apksigner..."
        "$apksigner_bin" sign \
            --ks "$VELA_KEYSTORE_PATH" \
            --ks-pass env:VELA_KEYSTORE_PASSWORD \
            --ks-key-alias "$VELA_KEY_ALIAS" \
            --key-pass env:VELA_KEY_PASSWORD \
            --out "$target_apk" \
            "$src_apk"
        "$apksigner_bin" verify --verbose "$target_apk" >/dev/null
        SIGN_MODE="signed"
    elif [ -f "$APK_SIGNED_GRADLE" ]; then
        local apksigner_bin
        apksigner_bin="$(find_apksigner || true)"
        if [ -z "$apksigner_bin" ]; then
            echo "[vela] ERROR: apksigner not found in PATH or Android SDK build-tools to verify Gradle-signed APK" >&2
            exit 1
        fi
        cp "$APK_SIGNED_GRADLE" "$target_apk"
        "$apksigner_bin" verify --verbose "$target_apk" >/dev/null
        SIGN_MODE="signed"
    else
        echo "[vela] ERROR: No signed APK (${abi}) found. Set VELA_KEYSTORE_PATH/VELA_KEYSTORE_PASSWORD/VELA_KEY_ALIAS/VELA_KEY_PASSWORD or VELA_ALLOW_UNSIGNED=1." >&2
        exit 1
    fi
}

assemble_release_apk() {
    local abi="$1"
    # Remove any stale release APKs from previous runs so they can never be packaged by mistake.
    rm -f "$APK_RELEASE_DIR"/*.apk

    echo "[vela] Building Android release APK (${abi})..."
    (
        cd "$ROOT/android"
        VELA_VERSION_NAME="${VELA_VERSION:-${VELA_VERSION_NAME:-}}" \
        VELA_VERSION_CODE="${VELA_VERSION_CODE:-}" \
        ./gradlew :app:assembleRelease \
            -PVELA_ANDROID_ABI="$abi" \
            -PVELA_STRICT_NATIVE_FRESHNESS=true
    )
}

# 1. Package arm64-v8a APK (reusing pre-assembled Gradle APK when VELA_SKIP_GRADLE_ASSEMBLE=1).
if [ "${VELA_SKIP_GRADLE_ASSEMBLE:-0}" = "1" ]; then
    echo "[vela] Reusing pre-assembled Android arm64-v8a release APK (VELA_SKIP_GRADLE_ASSEMBLE=1)..."
else
    assemble_release_apk "arm64-v8a"
fi
finalize_apk "arm64-v8a" "$WORK/Vela-android-arm64.apk"

ASSETS=(Vela-android-arm64.apk)

# 2. Package clean single-ABI armeabi-v7a APK when enabled.
if [ "$INCLUDE_ARMV7" = "1" ]; then
    assemble_release_apk "armeabi-v7a"
    finalize_apk "armeabi-v7a" "$WORK/Vela-android-armv7.apk"
    ASSETS+=(Vela-android-armv7.apk)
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

def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open('rb') as stream:
        for block in iter(lambda: stream.read(1 << 20), b''):
            digest.update(block)
    return digest.hexdigest()

arm64_path = work / 'Vela-android-arm64.apk'
arm64_sha = sha256_file(arm64_path)
arm64_url = f'https://github.com/Surfire/Vela/releases/download/v{version}/{arm64_path.name}'

abis = {
    'arm64-v8a': {
        'url': arm64_url,
        'sha256': arm64_sha,
    }
}

armv7_path = work / 'Vela-android-armv7.apk'
if armv7_path.is_file():
    armv7_sha = sha256_file(armv7_path)
    armv7_url = f'https://github.com/Surfire/Vela/releases/download/v{version}/{armv7_path.name}'
    abis['armeabi-v7a'] = {
        'url': armv7_url,
        'sha256': armv7_sha,
    }
    print(f'{armv7_path.name} SHA-256: {armv7_sha}')

manifest = {
    'version': version,
    'version_code': version_code,
    'sha256': arm64_sha,
    'url': arm64_url,
    'notes': notes_path.read_text(encoding='utf-8').strip(),
    'min_sdk': min_sdk,
    'abis': abis,
}
(work / 'vela-update-android.json').write_text(
    json.dumps(manifest, ensure_ascii=False, indent=2) + '\n',
    encoding='utf-8',
)
print(f'{arm64_path.name} SHA-256: {manifest["sha256"]}')
PY

ASSETS+=(vela-update-android.json)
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
