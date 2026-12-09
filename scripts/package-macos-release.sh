#!/bin/sh
# Package a clean macOS release bundle, DMG, archive, SHA256SUMS, and update feed.
set -eu
if [ "$#" -ne 2 ]; then
    echo "Usage: VELA_SIGN_IDENTITY=... VELA_MANIFEST_KEY=... $0 OUTPUT_DIRECTORY RELEASE_NOTES.txt" >&2
    echo "   or: VELA_ALLOW_UNSIGNED=1 $0 OUTPUT_DIRECTORY RELEASE_NOTES.txt" >&2
    exit 2
fi

ALLOW_UNSIGNED="${VELA_ALLOW_UNSIGNED:-0}"
if [ "$ALLOW_UNSIGNED" = "1" ]; then
    unset VELA_SIGN_IDENTITY VELA_SIGN_KEYCHAIN VELA_NOTARY_PROFILE
else
    : "${VELA_SIGN_IDENTITY:?Set VELA_SIGN_IDENTITY (or VELA_ALLOW_UNSIGNED=1 for community ad-hoc build)}"
    : "${VELA_MANIFEST_KEY:?Set VELA_MANIFEST_KEY to the PEM private key of the app signing identity}"
fi

mkdir -p "$1"
out=$(cd "$1" && pwd -P)
absolute_path() { /usr/bin/python3 -c 'from pathlib import Path; import sys; print(Path(sys.argv[1]).expanduser().resolve(strict=True))' "$1"; }
notes=$(absolute_path "$2")
key=
if [ "$ALLOW_UNSIGNED" != "1" ]; then
    key=$(absolute_path "$VELA_MANIFEST_KEY")
fi

cd "$(dirname "$0")/.."
[ "$(uname -m)" = arm64 ] || { echo "Package releases on Apple Silicon." >&2; exit 1; }
work=$(mktemp -d "${TMPDIR:-/tmp}/vela-release.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
app="$work/VelaHost.app"

if [ "$ALLOW_UNSIGNED" = "1" ]; then
    VELA_CODESIGN_IDENTITY="-" VELA_BUILD_APP_DIR="$app" scripts/build-macos-app.sh
else
    VELA_SKIP_SIGN=1 VELA_BUILD_APP_DIR="$app" scripts/build-macos-app.sh
    set -- --force --deep --sign "$VELA_SIGN_IDENTITY" --options runtime --timestamp
    if [ -n "${VELA_SIGN_KEYCHAIN:-}" ]; then
        keychain=$(absolute_path "$VELA_SIGN_KEYCHAIN")
        set -- "$@" --keychain "$keychain"
    fi
    /usr/bin/codesign "$@" "$app"
    /usr/bin/codesign --verify --deep --strict --verbose=2 "$app"
fi

# Notarize public Developer ID releases before computing published digests.
if [ "$ALLOW_UNSIGNED" != "1" ] && [ -n "${VELA_NOTARY_PROFILE:-}" ]; then
    /usr/bin/ditto -c -k --keepParent "$app" "$work/notarize.zip"
    xcrun notarytool submit "$work/notarize.zip" --keychain-profile "$VELA_NOTARY_PROFILE" --wait
    xcrun stapler staple "$app"
fi

# Package clean drag-and-drop DMG before ZIP archive generation.
dmg_stage="$work/dmg-root"
mkdir -p "$dmg_stage"
/usr/bin/ditto "$app" "$dmg_stage/VelaHost.app"
ln -s /Applications "$dmg_stage/Applications"
/usr/bin/hdiutil create -volname "Vela" -srcfolder "$dmg_stage" -ov -format UDZO "$work/Vela-macos-arm64.dmg" >/dev/null

/usr/bin/python3 - "$work" "$notes" <<'PY'
import hashlib
import json
import os
from pathlib import Path
import plistlib
import shutil
import stat
import sys
import zipfile

work, notes = map(Path, sys.argv[1:])
app = work / 'VelaHost.app'
archive = work / 'Vela-macos-arm64.zip'
with zipfile.ZipFile(archive, 'w') as zf:
    # Fixed timestamps, sorted UTF-8 paths, no host xattrs; preserve modes and symlinks.
    for path in [app, *sorted(app.rglob('*'))]:
        mode = path.lstat().st_mode
        entry = zipfile.ZipInfo(path.relative_to(work).as_posix() + ('/' if stat.S_ISDIR(mode) else ''))
        entry.create_system = 3  # UNIX
        entry.external_attr = mode << 16
        if stat.S_ISLNK(mode):
            zf.writestr(entry, os.fsencode(os.readlink(path)))
        elif stat.S_ISDIR(mode):
            zf.writestr(entry, b'')
        else:
            entry.compress_type = zipfile.ZIP_DEFLATED
            with path.open('rb') as source, zf.open(entry, 'w') as target:
                shutil.copyfileobj(source, target)

with archive.open('rb') as stream:
    digest = hashlib.sha256()
    for block in iter(lambda: stream.read(1 << 20), b''):
        digest.update(block)

info = plistlib.loads((app / 'Contents/Info.plist').read_bytes())
version = info['CFBundleShortVersionString']
build = info['CFBundleVersion']
min_macos = info.get('LSMinimumSystemVersion', '15.0')
manifest = {
    'version': version,
    'build': build,
    'sha256': digest.hexdigest(),
    'url': f'https://github.com/Surfire/Vela/releases/download/v{version}/{archive.name}',
    'notes': notes.read_text(encoding='utf-8').strip(),
    'min_macos': min_macos,
}
(work / 'vela-update-macos.json').write_text(
    json.dumps(manifest, ensure_ascii=False, indent=2) + '\n',
    encoding='utf-8',
)
print(f'{archive.name} SHA-256: {manifest["sha256"]}')
PY

assets="Vela-macos-arm64.dmg Vela-macos-arm64.zip vela-update-macos.json"
if [ "$ALLOW_UNSIGNED" != "1" ]; then
    # OpenSSL rejects keys that do not match the leaf certificate of the actual signed bundle.
    /usr/bin/codesign -d --extract-certificates="$work/cert-" "$app"
    /usr/bin/openssl x509 -inform DER -in "$work/cert-0" -out "$work/leaf.pem"
    /usr/bin/openssl cms -sign -binary -nodetach -md sha256 -outform DER \
        -signer "$work/leaf.pem" -inkey "$key" -in "$work/vela-update-macos.json" -out "$work/vela-update-macos.json.cms"
    assets="$assets vela-update-macos.json.cms"
fi

# Generate and verify SHA256SUMS.txt over bare filenames so `shasum -a 256 -c` verifies cleanly anywhere.
(cd "$work" && /usr/bin/shasum -a 256 $assets > SHA256SUMS.txt && /usr/bin/shasum -a 256 -c SHA256SUMS.txt)

for asset in $assets SHA256SUMS.txt; do
    mv -f "$work/$asset" "$out/$asset"
done
printf 'Release assets (%s): %s\n' "$([ "$ALLOW_UNSIGNED" = "1" ] && echo "ad-hoc" || echo "signed")" "$out"
