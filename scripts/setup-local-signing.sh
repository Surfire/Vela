#!/usr/bin/env bash
# One-time setup: create a reusable local Code Signing certificate ("Vela Local Code Signing")
# in the current user's macOS login keychain and sign VelaHost.app so macOS TCC preserves
# Accessibility and Screen Recording permissions across rebuilds and in-place updates
# without an Apple Developer ID.
set -euo pipefail

IDENTITY="${VELA_CODESIGN_IDENTITY:-Vela Local Code Signing}"
BUNDLE_ID="app.vela.host"
LOGIN_KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"

CERT_ONLY=0
APP_PATH="/Applications/VelaHost.app"
if [[ "${1:-}" == "--cert-only" ]]; then
    CERT_ONLY=1
elif [[ -n "${1:-}" ]]; then
    APP_PATH="$1"
fi

if [[ "$CERT_ONLY" != "1" && ! -d "$APP_PATH" ]]; then
    echo "Error: VelaHost.app not found at $APP_PATH" >&2
    echo "Usage: $0 [/Applications/VelaHost.app | --cert-only]" >&2
    exit 1
fi

if ! /usr/bin/security find-identity -p codesigning "$LOGIN_KEYCHAIN" 2>/dev/null | grep -Fq "\"$IDENTITY\""; then
    echo "[vela] Creating local code-signing identity '$IDENTITY' in $LOGIN_KEYCHAIN..."
    WORK="$(mktemp -d "${TMPDIR:-/tmp}/vela-local-cert.XXXXXXXX")"
    chmod 700 "$WORK"
    trap 'rm -rf "$WORK"' EXIT

    cat >"$WORK/ext.cnf" <<EOF
[req]
distinguished_name = dn
x509_extensions = v3_codesign
prompt = no

[dn]
CN = $IDENTITY

[v3_codesign]
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
EOF

    /usr/bin/openssl req -x509 -newkey rsa:2048 -nodes \
        -keyout "$WORK/key.pem" -out "$WORK/cert.pem" \
        -days 3650 -config "$WORK/ext.cnf" 2>/dev/null

    PASS="$(/usr/bin/openssl rand -hex 16)"
    /usr/bin/openssl pkcs12 -export -legacy \
        -inkey "$WORK/key.pem" -in "$WORK/cert.pem" \
        -out "$WORK/identity.p12" -passout "pass:$PASS" 2>/dev/null || \
    /usr/bin/openssl pkcs12 -export \
        -inkey "$WORK/key.pem" -in "$WORK/cert.pem" \
        -out "$WORK/identity.p12" -passout "pass:$PASS" 2>/dev/null

    /usr/bin/security import "$WORK/identity.p12" \
        -k "$LOGIN_KEYCHAIN" -P "$PASS" -T /usr/bin/codesign >/dev/null
    echo "[vela] Created '$IDENTITY' in $LOGIN_KEYCHAIN."
else
    echo "[vela] Reusing existing '$IDENTITY' in $LOGIN_KEYCHAIN."
fi

if [[ "$CERT_ONLY" == "1" ]]; then
    echo "[vela] Certificate ready. Future ./scripts/build-macos-app.sh runs will auto-sign with '$IDENTITY'."
    exit 0
fi

echo "[vela] Signing $APP_PATH with '$IDENTITY'..."
/usr/bin/xattr -dr com.apple.quarantine "$APP_PATH" 2>/dev/null || true
/usr/bin/codesign --force --sign "$IDENTITY" --timestamp=none --identifier "$BUNDLE_ID" "$APP_PATH"
/usr/bin/codesign --verify --deep --strict --all-architectures "$APP_PATH"
/usr/bin/codesign -dr - "$APP_PATH" 2>&1 || true

echo "[vela] Done! Future rebuilds and in-app updates of $APP_PATH will re-sign with '$IDENTITY' and preserve macOS Accessibility & Screen Recording permissions."
