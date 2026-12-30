#!/usr/bin/env bash
# Run full Vela macOS verification locally and optionally attest HEAD on GitHub.
# Usage:
#   scripts/local-verify-macos.sh [--release] [--push] [--attest]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"

ATTEST=0
PUSH=0
PROFILE="dev-fast"
CONTEXT="vela/local-macos-verified"

usage() {
  cat <<'EOF'
Usage: scripts/local-verify-macos.sh [OPTIONS]

Run Vela's full local macOS verification suite (FFI header parity, Rust fmt/clippy/
nextest/doctests, macOS Rust FFI build, Swift build/test with -warnings-as-errors,
version sync, design tokens, and privacy scan).

Options:
  --attest    Post GitHub Commit Status 'vela/local-macos-verified' for HEAD
              after 100% pass (requires clean git tree and macOS).
  --push      Push current non-main branch to origin AFTER 100% pass and
              BEFORE posting the attestation status.
  --release   Build Rust vela-ffi with the 'release' profile instead of 'dev-fast'.
  -h, --help  Show this help message.
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --attest)
      ATTEST=1
      ;;
    --push)
      PUSH=1
      ;;
    --release)
      PROFILE="release"
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      printf 'error: unknown option: %s\n' "$1" >&2
      usage >&2
      exit 2
      ;;
  esac
  shift
done

if [ "$(uname -s)" != "Darwin" ]; then
  printf 'error: scripts/local-verify-macos.sh must be run on macOS (Darwin), found %s\n' "$(uname -s)" >&2
  exit 1
fi

require_clean_tree() {
  local dirty
  dirty="$(git status --porcelain)"
  if [ -n "$dirty" ]; then
    printf 'error: --attest requires a 100%% clean git working tree; uncommitted changes found:\n%s\n' "$dirty" >&2
    exit 1
  fi
}

resolve_github_repo() {
  if [ -n "${GH_REPO:-}" ]; then
    printf '%s\n' "$GH_REPO"
    return 0
  fi
  local remote_url=""
  remote_url="$(git remote get-url origin 2>/dev/null || true)"
  if [[ "$remote_url" =~ github\.com[:/]([^/]+/[^/.]+)(\.git)?$ ]]; then
    printf '%s\n' "${BASH_REMATCH[1]}"
    return 0
  fi
  gh repo view --json nameWithOwner -q .nameWithOwner
}

BRANCH=""
if [ "$PUSH" -eq 1 ]; then
  BRANCH="$(git symbolic-ref --quiet --short HEAD || true)"
  if [ -z "$BRANCH" ]; then
    printf 'error: --push requires a named branch (detached HEAD is not supported)\n' >&2
    exit 1
  fi
  if [ "$BRANCH" = "main" ]; then
    printf 'error: --push refuses to push directly to main; use a feature branch / PR\n' >&2
    exit 1
  fi
fi

START_HEAD_SHA="$(git rev-parse HEAD)"
START_TREE_SHA="$(git rev-parse 'HEAD^{tree}')"
REPO=""

if [ "$ATTEST" -eq 1 ]; then
  require_clean_tree
  if ! command -v gh >/dev/null 2>&1; then
    printf 'error: --attest requires GitHub CLI (gh)\n' >&2
    exit 1
  fi
  if ! gh auth status >/dev/null 2>&1; then
    printf 'error: --attest requires an authenticated gh session (run: gh auth login)\n' >&2
    exit 1
  fi
  REPO="$(resolve_github_repo)"
  if [ -z "$REPO" ]; then
    printf 'error: unable to resolve GitHub repository (set GH_REPO=owner/repo)\n' >&2
    exit 1
  fi
fi

START_TS="$(date +%s)"
echo "[vela] Starting local macOS verification (profile=${PROFILE}, head=${START_HEAD_SHA:0:12}, tree=${START_TREE_SHA:0:12})..."

echo "[vela] 1/10 Checking FFI header parity..."
diff -u core/vela-ffi/include/vela_ffi.h macos/Sources/CVelaCore/include/vela_ffi.h

echo "[vela] 2/10 Checking Rust formatting..."
cargo fmt --manifest-path core/Cargo.toml --all --check

echo "[vela] 3/10 Running Rust clippy..."
cargo clippy --manifest-path core/Cargo.toml --workspace --locked --all-targets -- -D warnings

echo "[vela] 4/10 Running Rust workspace unit/integration tests..."
if cargo nextest --version >/dev/null 2>&1; then
  cargo nextest run --manifest-path core/Cargo.toml --locked --workspace \
    -E 'not (test(=wan_150ms_1pct_perf_gate) | test(=eu240_2pct_perf_gate) | test(=mobile_5g_60ms_spikes_perf_gate))'
else
  echo "[vela] cargo-nextest not found; falling back to cargo test..."
  cargo test --manifest-path core/Cargo.toml --locked --workspace -- \
    --skip wan_150ms_1pct_perf_gate \
    --skip eu240_2pct_perf_gate \
    --skip mobile_5g_60ms_spikes_perf_gate
fi

echo "[vela] 5/10 Running Rust doctests..."
cargo test --manifest-path core/Cargo.toml --locked --workspace --doc

echo "[vela] 6/10 Building Rust vela-ffi for macOS (${PROFILE})..."
VELA_RUST_PROFILE="$PROFILE" ./scripts/build-rust-macos.sh

echo "[vela] 7/10 Building and testing Swift packages (-warnings-as-errors)..."
(cd macos && swift build --build-tests -Xswiftc -warnings-as-errors && swift test --skip-build)

echo "[vela] 8/10 Checking version sync..."
python3 -B scripts/check-version-sync.py --strict

echo "[vela] 9/10 Checking design tokens..."
python3 -B scripts/check-design-tokens.py

echo "[vela] 10/10 Running privacy scan..."
scripts/privacy-scan.sh

ELAPSED="$(( $(date +%s) - START_TS ))"
echo "[vela] Local macOS verification passed in ${ELAPSED}s."

if [ "$PUSH" -eq 1 ]; then
  CURRENT_BRANCH="$(git symbolic-ref --quiet --short HEAD || true)"
  if [ -z "$CURRENT_BRANCH" ] || [ "$CURRENT_BRANCH" = "main" ]; then
    printf 'error: refusing to push branch %q\n' "$CURRENT_BRANCH" >&2
    exit 1
  fi
  echo "[vela] Pushing branch ${CURRENT_BRANCH} to origin..."
  git push -u origin "$CURRENT_BRANCH"
fi

if [ "$ATTEST" -eq 1 ]; then
  require_clean_tree
  HEAD_SHA="$(git rev-parse HEAD)"
  TREE_SHA="$(git rev-parse 'HEAD^{tree}')"
  if [ "$HEAD_SHA" != "$START_HEAD_SHA" ] || [ "$TREE_SHA" != "$START_TREE_SHA" ]; then
    printf 'error: HEAD changed during verification (%s -> %s); refusing to attest\n' "$START_HEAD_SHA" "$HEAD_SHA" >&2
    exit 1
  fi
  if ! gh api "repos/${REPO}/commits/${HEAD_SHA}" >/dev/null 2>&1; then
    printf 'error: commit %s does not exist on GitHub (%s); push your branch first (or pass --push)\n' "$HEAD_SHA" "$REPO" >&2
    exit 1
  fi

  ARCH="$(uname -m)"
  MACOS_VER="$(sw_vers -productVersion)"
  DESCRIPTION="tree=${TREE_SHA} arch=${ARCH} macOS=${MACOS_VER} ${ELAPSED}s"
  if [ "${#DESCRIPTION}" -gt 140 ]; then
    printf 'error: commit status description exceeds 140 chars (%d): %s\n' "${#DESCRIPTION}" "$DESCRIPTION" >&2
    exit 1
  fi

  echo "[vela] Posting GitHub Commit Status (${CONTEXT}) on ${REPO}@${HEAD_SHA:0:12}..."
  gh api -X POST "repos/${REPO}/statuses/${HEAD_SHA}" \
    -f state=success \
    -f context="$CONTEXT" \
    -f description="$DESCRIPTION" >/dev/null
  echo "[vela] Attested ${REPO}@${HEAD_SHA:0:12}: ${CONTEXT} (${DESCRIPTION})"
fi
