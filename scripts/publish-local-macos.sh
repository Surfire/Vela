#!/usr/bin/env bash
# Package macOS Apple Silicon release artifacts locally, verify metadata, and upload to an existing GitHub Release.
# Intended for fast-track RC releases when cloud macos-15 builds are skipped (`include_macos=false`).
# Refuses GA tags by default unless `--allow-ga` is explicitly passed.
set -euo pipefail

SCRIPT_PATH="${BASH_SOURCE[0]}"
ROOT="$(cd "$(dirname "$SCRIPT_PATH")/.." && pwd)"

TAG=""
REPO="Surfire/Vela"
DRY_RUN=0
SKIP_TESTS=0
ALLOW_GA=0
RUN_SELF_TEST=0
GH_BIN="${GH_BIN:-gh}"
PYTHON_BIN="${PYTHON_BIN:-python3}"

usage() {
  cat <<'EOF'
Usage: scripts/publish-local-macos.sh <tag> [OPTIONS]
       scripts/publish-local-macos.sh --self-test

Package macOS Apple Silicon release assets locally via scripts/package-macos-release.sh,
verify DMG/ZIP metadata via scripts/verify-artifact-metadata.py, and upload to an
existing GitHub Release.

Options:
  --dry-run           Print planned commands without building or uploading
  --skip-tests        Skip local Swift test execution before packaging
  --allow-ga          Allow uploading to a non-prerelease (GA) GitHub Release
  --repo <owner/repo> Target GitHub repository (default: Surfire/Vela)
  --self-test         Run fast offline self-test with temporary mock shims
  -h, --help          Show this help message

Environment:
  VELA_SIGN_IDENTITY  If set, sign with Developer ID instead of ad-hoc (VELA_ALLOW_UNSIGNED=1)
  VELA_BUILD_NUMBER   Override build number (defaults to scripts/build-macos-app.sh value)
EOF
}

log_info() {
  printf '[vela-local-macos] %s\n' "$*"
}

log_err() {
  printf '[vela-local-macos] ERROR: %s\n' "$*" >&2
}

run_cmd() {
  if [ "$DRY_RUN" = "1" ]; then
    printf '[vela-local-macos][dry-run]'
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
      --dry-run)
        DRY_RUN=1
        shift
        ;;
      --skip-tests)
        SKIP_TESTS=1
        shift
        ;;
      --allow-ga)
        ALLOW_GA=1
        shift
        ;;
      --repo)
        [ "$#" -ge 2 ] || { log_err "--repo requires a value"; exit 2; }
        REPO="$2"
        shift 2
        ;;
      --self-test)
        RUN_SELF_TEST=1
        shift
        ;;
      -h|--help)
        usage
        exit 0
        ;;
      -*)
        log_err "Unknown option: $1"
        usage >&2
        exit 2
        ;;
      *)
        if [ -n "$TAG" ]; then
          log_err "Multiple tags specified: '$TAG' and '$1'"
          exit 2
        fi
        TAG="$1"
        shift
        ;;
    esac
  done

  if [ "$RUN_SELF_TEST" -eq 0 ] && [ -z "$TAG" ]; then
    log_err "Release tag is required (e.g. v0.9.1-rc.1)."
    usage >&2
    exit 2
  fi
}

validate_tag() {
  local tag="$1"
  if [[ ! "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
    log_err "Invalid release tag '$tag' (expected vX.Y.Z or vX.Y.Z-rc.N)."
    exit 1
  fi
  local version="${tag#v}"
  if [[ "$version" != *-* ]] && [ "$ALLOW_GA" != "1" ]; then
    log_err "Refusing local macOS upload for GA tag '$tag' without --allow-ga (GA releases should build on cloud macos-15 for full SLSA provenance)."
    exit 1
  fi
}

resolve_default_build_number() {
  if [ -n "${VELA_BUILD_NUMBER:-}" ]; then
    printf '%s\n' "$VELA_BUILD_NUMBER"
    return 0
  fi
  "$PYTHON_BIN" -c '
import pathlib, re, sys
t = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
m = re.search(r"VELA_BUILD_NUMBER=\"\$\{VELA_BUILD_NUMBER:-(\d+)\}\"", t)
assert m, "VELA_BUILD_NUMBER default not found"
print(m.group(1))
' "$ROOT/scripts/build-macos-app.sh"
}

verify_sha256sums() {
  local dir="$1"
  if command -v shasum >/dev/null 2>&1; then
    (cd "$dir" && shasum -a 256 -c SHA256SUMS.txt)
  else
    (cd "$dir" && sha256sum -c SHA256SUMS.txt)
  fi
}

publish_local_macos() {
  validate_tag "$TAG"

  local os_name="${VELA_UNAME_S:-$(uname -s)}"
  local arch_name="${VELA_UNAME_M:-$(uname -m)}"
  if [ "$DRY_RUN" != "1" ]; then
    if [ "$os_name" != "Darwin" ] || [ "$arch_name" != "arm64" ]; then
      log_err "Local macOS release packaging requires Apple Silicon macOS (got ${os_name}/${arch_name})."
      exit 1
    fi
  fi

  local version="${TAG#v}"
  local build_num
  build_num="$(resolve_default_build_number)"

  log_info "Target release: repo=$REPO tag=$TAG version=$version build=$build_num"

  log_info "Verifying manifest version sync for $TAG..."
  run_cmd "$PYTHON_BIN" -B "$ROOT/scripts/check-version-sync.py" --strict --tag "$TAG"

  if [ "$SKIP_TESTS" != "1" ]; then
    log_info "Running Swift package tests..."
    if [ "$DRY_RUN" = "1" ]; then
      run_cmd bash -c "cd $(printf '%q' "$ROOT/macos") && swift test"
    else
      (cd "$ROOT/macos" && swift test)
    fi
  else
    log_info "Skipping local Swift tests (--skip-tests)."
  fi

  local work_dir
  work_dir="$(mktemp -d "${TMPDIR:-/tmp}/vela-local-macos.XXXXXXXX")"
  trap 'rm -rf "${work_dir:-}"' RETURN

  local notes_file="$work_dir/vela-notes.txt"
  local dist_dir="$work_dir/dist"

  log_info "Rendering release notes summary from CHANGELOG.md..."
  run_cmd "$PYTHON_BIN" -B "$ROOT/scripts/render-release-notes.py" summary \
    --changelog "$ROOT/CHANGELOG.md" \
    --tag "$TAG" \
    --fallback "Vela $TAG (macOS 15+ Apple Silicon)" \
    --strict \
    --output "$notes_file"

  log_info "Packaging macOS release artifacts..."
  if [ -n "${VELA_SIGN_IDENTITY:-}" ]; then
    run_cmd env \
      VELA_VERSION="$version" \
      VELA_BUILD_NUMBER="$build_num" \
      VELA_SIGN_IDENTITY="$VELA_SIGN_IDENTITY" \
      "$ROOT/scripts/package-macos-release.sh" "$dist_dir" "$notes_file"
  else
    run_cmd env \
      VELA_VERSION="$version" \
      VELA_BUILD_NUMBER="$build_num" \
      VELA_ALLOW_UNSIGNED=1 \
      "$ROOT/scripts/package-macos-release.sh" "$dist_dir" "$notes_file"
  fi

  if [ "$DRY_RUN" = "1" ]; then
    log_info "[dry-run] Would verify SHA256SUMS.txt in $dist_dir"
  else
    log_info "Verifying local SHA256SUMS.txt..."
    verify_sha256sums "$dist_dir"
  fi

  log_info "Verifying macOS ZIP and DMG metadata..."
  run_cmd "$PYTHON_BIN" -B "$ROOT/scripts/verify-artifact-metadata.py" macos \
    --zip "$dist_dir/Vela-macos-arm64.zip" \
    --expected-version "$version" \
    --expected-build "$build_num"
  run_cmd "$PYTHON_BIN" -B "$ROOT/scripts/verify-artifact-metadata.py" macos \
    --dmg "$dist_dir/Vela-macos-arm64.dmg" \
    --expected-version "$version" \
    --expected-build "$build_num"

  log_info "Verifying GitHub Release $TAG exists in $REPO..."
  run_cmd "$GH_BIN" release view "$TAG" -R "$REPO"

  log_info "Uploading macOS assets to GitHub Release $TAG..."
  run_cmd "$GH_BIN" release upload "$TAG" \
    "$dist_dir/Vela-macos-arm64.dmg" \
    "$dist_dir/Vela-macos-arm64.zip" \
    "$dist_dir/vela-update-macos.json" \
    --clobber -R "$REPO"

  log_info "Local macOS publish complete for $REPO@$TAG."
}

run_self_test() {
  local tmp
  tmp="$(mktemp -d "${TMPDIR:-/tmp}/vela-local-macos-test.XXXXXXXX")"
  trap 'rm -rf "${tmp:-}"' RETURN

  # 1. GA tag without --allow-ga must be refused.
  if bash "$SCRIPT_PATH" v0.9.1 --dry-run >/dev/null 2>&1; then
    log_err "self-test expected GA tag v0.9.1 without --allow-ga to fail"
    return 1
  fi

  # 2. GA tag with --allow-ga --dry-run must succeed.
  local out_ga
  out_ga="$(bash "$SCRIPT_PATH" v0.9.1 --allow-ga --dry-run --skip-tests 2>&1)"
  case "$out_ga" in
    *"package-macos-release.sh"*"gh release upload v0.9.1"*) ;;
    *) log_err "self-test GA --allow-ga --dry-run output unexpected: $out_ga"; return 1 ;;
  esac

  # 3. Prerelease dry-run must succeed cleanly.
  local out_rc
  out_rc="$(bash "$SCRIPT_PATH" v0.9.1-rc.1 --dry-run --repo Surfire/Vela 2>&1)"
  case "$out_rc" in
    *"check-version-sync.py --strict --tag v0.9.1-rc.1"*"verify-artifact-metadata.py macos"*"release upload v0.9.1-rc.1"*) ;;
    *) log_err "self-test RC --dry-run output unexpected: $out_rc"; return 1 ;;
  esac

  # 4. Full mock execution verifying packaging, metadata checks, and gh upload without touching real releases.
  local fake_repo="$tmp/repo"
  mkdir -p "$fake_repo/scripts" "$fake_repo/macos" "$tmp/bin"
  cp "$SCRIPT_PATH" "$fake_repo/scripts/publish-local-macos.sh"
  chmod +x "$fake_repo/scripts/publish-local-macos.sh"
  printf 'VELA_BUILD_NUMBER="${VELA_BUILD_NUMBER:-71}"\n' > "$fake_repo/scripts/build-macos-app.sh"
  printf '# Changelog\n' > "$fake_repo/CHANGELOG.md"

  cat > "$fake_repo/scripts/check-version-sync.py" <<'EOF'
#!/usr/bin/env python3
import os, sys
with open(os.environ["MOCK_LOG"], "a", encoding="utf-8") as fh:
    fh.write("VERSION_SYNC " + " ".join(sys.argv[1:]) + "\n")
EOF
  cat > "$fake_repo/scripts/render-release-notes.py" <<'EOF'
#!/usr/bin/env python3
import os, pathlib, sys
with open(os.environ["MOCK_LOG"], "a", encoding="utf-8") as fh:
    fh.write("RENDER_NOTES " + " ".join(sys.argv[1:]) + "\n")
if "--output" in sys.argv:
    out_idx = sys.argv.index("--output") + 1
    pathlib.Path(sys.argv[out_idx]).write_text("Mock release notes\n", encoding="utf-8")
EOF
  cat > "$fake_repo/scripts/package-macos-release.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
out="$1"
mkdir -p "$out"
echo "PACKAGE_MACOS version=${VELA_VERSION:-} build=${VELA_BUILD_NUMBER:-} unsigned=${VELA_ALLOW_UNSIGNED:-0}" >> "${MOCK_LOG:?}"
printf 'dmg-bytes\n' > "$out/Vela-macos-arm64.dmg"
printf 'zip-bytes\n' > "$out/Vela-macos-arm64.zip"
printf '{"version":"0.9.1-rc.1"}\n' > "$out/vela-update-macos.json"
if command -v shasum >/dev/null 2>&1; then
  (cd "$out" && shasum -a 256 Vela-macos-arm64.dmg Vela-macos-arm64.zip vela-update-macos.json > SHA256SUMS.txt)
else
  (cd "$out" && sha256sum Vela-macos-arm64.dmg Vela-macos-arm64.zip vela-update-macos.json > SHA256SUMS.txt)
fi
EOF
  cat > "$fake_repo/scripts/verify-artifact-metadata.py" <<'EOF'
#!/usr/bin/env python3
import os, sys
with open(os.environ["MOCK_LOG"], "a", encoding="utf-8") as fh:
    fh.write("VERIFY_META " + " ".join(sys.argv[1:]) + "\n")
EOF
  cat > "$tmp/bin/gh" <<'EOF'
#!/usr/bin/env bash
echo "GH_CALL $*" >> "${MOCK_LOG:?}"
EOF
  chmod +x \
    "$fake_repo/scripts/check-version-sync.py" \
    "$fake_repo/scripts/render-release-notes.py" \
    "$fake_repo/scripts/package-macos-release.sh" \
    "$fake_repo/scripts/verify-artifact-metadata.py" \
    "$tmp/bin/gh"

  local mock_log="$tmp/mock.log"
  : > "$mock_log"
  MOCK_LOG="$mock_log" GH_BIN="$tmp/bin/gh" VELA_UNAME_S="Darwin" VELA_UNAME_M="arm64" \
    bash "$fake_repo/scripts/publish-local-macos.sh" v0.9.1-rc.1 --skip-tests --repo Surfire/Vela >/dev/null

  grep -q "VERSION_SYNC --strict --tag v0.9.1-rc.1" "$mock_log"
  grep -q "PACKAGE_MACOS version=0.9.1-rc.1 build=71 unsigned=1" "$mock_log"
  grep -q "VERIFY_META macos --zip .*Vela-macos-arm64.zip --expected-version 0.9.1-rc.1 --expected-build 71" "$mock_log"
  grep -q "VERIFY_META macos --dmg .*Vela-macos-arm64.dmg --expected-version 0.9.1-rc.1 --expected-build 71" "$mock_log"
  grep -q "GH_CALL release view v0.9.1-rc.1 -R Surfire/Vela" "$mock_log"
  grep -q "GH_CALL release upload v0.9.1-rc.1 .*Vela-macos-arm64.dmg .*Vela-macos-arm64.zip .*vela-update-macos.json --clobber -R Surfire/Vela" "$mock_log"

  log_info "publish-local-macos.sh self-test passed."
}

main() {
  parse_args "$@"
  if [ "$RUN_SELF_TEST" -eq 1 ]; then
    run_self_test
    return 0
  fi
  publish_local_macos
}

main "$@"
