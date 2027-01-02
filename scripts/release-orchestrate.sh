#!/usr/bin/env bash
# One-command pre-flight, safe tag/dispatch release, and Vela -> Vela-Pro sync orchestrator.
# Prevents common release footguns:
#   - dispatching release.yml before the remote git tag exists
#   - pushing a tag and forgetting to cancel the duplicate push run when custom flags are needed
#   - forgetting version-sync, privacy-scan, or main CI verification before tagging
set -euo pipefail

SCRIPT_PATH="${BASH_SOURCE[0]}"
ROOT="$(cd "$(dirname "$SCRIPT_PATH")/.." && pwd)"

SUBCMD=""
TAG=""
REPO="Surfire/Vela"
INCLUDE_ARMV7="auto"
INCLUDE_MACOS="true"
INCLUDE_WINDOWS="true"
PRO_REPO=""
OPEN_PR=0
DRY_RUN=0
RUN_SELF_TEST=0
GH_BIN="${GH_BIN:-gh}"
PYTHON_BIN="${PYTHON_BIN:-python3}"

usage() {
  cat <<'EOF'
Usage:
  scripts/release-orchestrate.sh preflight --tag <vX.Y.Z...> [--repo <owner/repo>] [--dry-run]
  scripts/release-orchestrate.sh release   --tag <vX.Y.Z...> [--include-armv7 auto|true|false] [--include-macos true|false] [--include-windows true|false] [--repo <owner/repo>] [--dry-run]
  scripts/release-orchestrate.sh sync-pro  --pro-repo <path> --tag <vX.Y.Z...> [--open-pr] [--dry-run]
  scripts/release-orchestrate.sh --self-test

Subcommands:
  preflight   Verify clean main branch, check-version-sync.py --strict --tag, privacy-scan.sh,
              and completed/success main CI (ci.yml) on HEAD.
  release     Run preflight, create & push tag safely, verify remote tag exists, and dispatch
              release.yml ONLY when custom flags differ from tag push defaults (cancelling any
              duplicate default push run cleanly).
  sync-pro    In a Vela-Pro checkout, fetch upstream/main, create sync/<tag>, merge upstream/main,
              run scripts/privacy-scan.sh, and optionally push + open a PR (--open-pr).

Options:
  --tag <tag>                 Release tag (e.g. v0.9.1-rc.1 or v0.9.1)
  --repo <owner/repo>         GitHub repository for gh CLI calls (default: Surfire/Vela)
  --include-armv7 <mode>      auto | true | false (default: auto)
  --include-macos <bool>      true | false (default: true)
  --include-windows <bool>    true | false (default: true)
  --pro-repo <path>           Local path to Vela-Pro repository (for sync-pro)
  --open-pr                   Push sync/<tag> and open a GitHub PR in Vela-Pro
  --dry-run                   Print planned mutations without modifying git remotes or GitHub
  --self-test                 Run fast offline self-test with synthetic local git repos and mock gh
  -h, --help                  Show this help message
EOF
}

log_info() {
  printf '[vela-release] %s\n' "$*"
}

log_err() {
  printf '[vela-release] ERROR: %s\n' "$*" >&2
}

run_cmd() {
  if [ "$DRY_RUN" = "1" ]; then
    printf '[vela-release][dry-run]'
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
  case "$1" in
    preflight|release|sync-pro)
      SUBCMD="$1"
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
      log_err "Unknown subcommand: $1"
      usage >&2
      exit 2
      ;;
  esac

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --tag)
        [ "$#" -ge 2 ] || { log_err "--tag requires a value"; exit 2; }
        TAG="$2"
        shift 2
        ;;
      --repo)
        [ "$#" -ge 2 ] || { log_err "--repo requires a value"; exit 2; }
        REPO="$2"
        shift 2
        ;;
      --include-armv7)
        [ "$#" -ge 2 ] || { log_err "--include-armv7 requires a value"; exit 2; }
        INCLUDE_ARMV7="$2"
        shift 2
        ;;
      --include-macos)
        [ "$#" -ge 2 ] || { log_err "--include-macos requires a value"; exit 2; }
        INCLUDE_MACOS="$2"
        shift 2
        ;;
      --include-windows)
        [ "$#" -ge 2 ] || { log_err "--include-windows requires a value"; exit 2; }
        INCLUDE_WINDOWS="$2"
        shift 2
        ;;
      --pro-repo)
        [ "$#" -ge 2 ] || { log_err "--pro-repo requires a value"; exit 2; }
        PRO_REPO="$2"
        shift 2
        ;;
      --open-pr)
        OPEN_PR=1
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
}

validate_tag() {
  if [ -z "$TAG" ]; then
    log_err "--tag is required."
    exit 2
  fi
  if [[ ! "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
    log_err "Invalid release tag '$TAG' (expected vX.Y.Z or vX.Y.Z-rc.N)."
    exit 1
  fi
}

validate_release_flags() {
  case "$INCLUDE_ARMV7" in
    auto|true|false) ;;
    *) log_err "Invalid --include-armv7 '$INCLUDE_ARMV7' (expected auto|true|false)"; exit 2 ;;
  esac
  case "$INCLUDE_MACOS" in
    true|false) ;;
    *) log_err "Invalid --include-macos '$INCLUDE_MACOS' (expected true|false)"; exit 2 ;;
  esac
  case "$INCLUDE_WINDOWS" in
    true|false) ;;
    *) log_err "Invalid --include-windows '$INCLUDE_WINDOWS' (expected true|false)"; exit 2 ;;
  esac
}

verify_main_ci_green() {
  local head_sha="$1"
  log_info "Checking main CI (ci.yml) status for commit $head_sha in $REPO..."
  local ci_json
  ci_json="$("$GH_BIN" run list \
    --repo "$REPO" \
    --workflow ci.yml \
    --commit "$head_sha" \
    --limit 20 \
    --json status,conclusion,databaseId,url)"

  local ci_result
  ci_result="$("$PYTHON_BIN" -c '
import json, sys
runs = json.loads(sys.argv[1] or "[]")
for run in runs:
    if run.get("status") == "completed" and run.get("conclusion") == "success":
        rid = run.get("databaseId", "")
        url = run.get("url", "")
        print(f"OK {rid} {url}".strip())
        sys.exit(0)
parts = []
for r in runs[:5]:
    rid = r.get("databaseId")
    st = r.get("status")
    conc = r.get("conclusion")
    parts.append(f"id={rid}({st}/{conc})")
summary = ", ".join(parts) or "no runs found"
print(f"FAIL {summary}")
sys.exit(1)
' "$ci_json")" || {
    log_err "main CI (ci.yml) is not completed/success for $head_sha ($ci_result)."
    exit 1
  }
  log_info "Verified green main CI: $ci_result"
}

cmd_preflight() {
  validate_tag

  local branch
  branch="$(git -C "$ROOT" rev-parse --abbrev-ref HEAD)"
  if [ "$branch" != "main" ]; then
    log_err "Preflight requires branch 'main' (currently on '$branch')."
    exit 1
  fi

  local dirty
  dirty="$(git -C "$ROOT" status --porcelain)"
  if [ -n "$dirty" ]; then
    log_err "Working tree is not clean. Commit or stash changes before releasing."
    exit 1
  fi

  local head_sha
  head_sha="$(git -C "$ROOT" rev-parse HEAD)"
  log_info "Repo clean on main ($head_sha)."

  log_info "Running check-version-sync.py --strict --tag $TAG..."
  "$PYTHON_BIN" -B "$ROOT/scripts/check-version-sync.py" --strict --tag "$TAG"

  log_info "Running privacy-scan.sh..."
  "$ROOT/scripts/privacy-scan.sh"

  verify_main_ci_green "$head_sha"
  log_info "Preflight passed for $TAG ($head_sha)."
}

cancel_duplicate_push_release_runs() {
  local head_sha="$1"
  local runs_json
  runs_json="$("$GH_BIN" run list \
    --repo "$REPO" \
    --workflow release.yml \
    --event push \
    --commit "$head_sha" \
    --limit 10 \
    --json databaseId,status)"

  local run_ids
  run_ids="$("$PYTHON_BIN" -c '
import json, sys
runs = json.loads(sys.argv[1] or "[]")
for run in runs:
    if run.get("status") in ("queued", "in_progress", "waiting", "pending", "requested"):
        rid = run.get("databaseId")
        if rid is not None:
            print(rid)
' "$runs_json")"

  if [ -z "$run_ids" ]; then
    return 0
  fi

  local rid
  while IFS= read -r rid; do
    [ -n "$rid" ] || continue
    log_info "Cancelling duplicate default tag-push release run #$rid..."
    run_cmd "$GH_BIN" run cancel "$rid" --repo "$REPO"
  done <<< "$run_ids"
}

cmd_release() {
  validate_tag
  validate_release_flags
  cmd_preflight

  local head_sha
  head_sha="$(git -C "$ROOT" rev-parse HEAD)"

  local needs_custom_dispatch=0
  if [ "$INCLUDE_ARMV7" != "auto" ] || [ "$INCLUDE_MACOS" != "true" ] || [ "$INCLUDE_WINDOWS" != "true" ]; then
    needs_custom_dispatch=1
  fi

  if git -C "$ROOT" rev-parse -q --verify "refs/tags/$TAG" >/dev/null 2>&1; then
    local tag_sha
    tag_sha="$(git -C "$ROOT" rev-list -n 1 "$TAG")"
    if [ "$tag_sha" != "$head_sha" ]; then
      log_err "Local tag '$TAG' already exists on $tag_sha (HEAD is $head_sha)."
      exit 1
    fi
    log_info "Local tag '$TAG' already points to HEAD ($head_sha)."
  else
    log_info "Creating git tag '$TAG' on $head_sha..."
    run_cmd git -C "$ROOT" tag "$TAG" "$head_sha"
  fi

  log_info "Pushing tag '$TAG' to origin..."
  run_cmd git -C "$ROOT" push origin "refs/tags/$TAG"

  if [ "$needs_custom_dispatch" = "0" ]; then
    log_info "Using default tag-push release workflow (include_armv7=auto, include_macos=true, include_windows=true); no manual dispatch needed."
    return 0
  fi

  if [ "$DRY_RUN" = "1" ]; then
    log_info "[dry-run] Would verify remote tag refs/tags/$TAG exists on origin before dispatching release.yml"
  else
    log_info "Verifying remote tag refs/tags/$TAG exists on origin before workflow_dispatch..."
    if ! git -C "$ROOT" ls-remote --exit-code --tags origin "refs/tags/$TAG" >/dev/null 2>&1; then
      log_err "Remote tag refs/tags/$TAG not found on origin; refusing to dispatch release.yml."
      exit 1
    fi
  fi

  cancel_duplicate_push_release_runs "$head_sha"

  log_info "Dispatching release.yml for $TAG (include_armv7=$INCLUDE_ARMV7 include_macos=$INCLUDE_MACOS include_windows=$INCLUDE_WINDOWS)..."
  run_cmd "$GH_BIN" workflow run release.yml \
    --repo "$REPO" \
    --ref "$TAG" \
    -f "tag=$TAG" \
    -f "include_armv7=$INCLUDE_ARMV7" \
    -f "include_macos=$INCLUDE_MACOS" \
    -f "include_windows=$INCLUDE_WINDOWS"

  log_info "Release dispatch complete for $TAG."
}

cmd_sync_pro() {
  validate_tag
  if [ -z "$PRO_REPO" ]; then
    log_err "sync-pro requires --pro-repo <path>."
    exit 2
  fi
  if [ ! -d "$PRO_REPO" ] || ! git -C "$PRO_REPO" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    log_err "--pro-repo '$PRO_REPO' is not a valid git repository."
    exit 1
  fi
  if ! git -C "$PRO_REPO" remote get-url upstream >/dev/null 2>&1; then
    log_err "Vela-Pro repository '$PRO_REPO' does not have an 'upstream' remote configured."
    exit 1
  fi
  local pro_dirty
  pro_dirty="$(git -C "$PRO_REPO" status --porcelain)"
  if [ -n "$pro_dirty" ]; then
    log_err "Vela-Pro working tree '$PRO_REPO' is not clean."
    exit 1
  fi

  local sync_branch="sync/$TAG"
  log_info "Fetching upstream/main in $PRO_REPO..."
  run_cmd git -C "$PRO_REPO" fetch upstream main

  local base_ref="main"
  if git -C "$PRO_REPO" remote get-url origin >/dev/null 2>&1; then
    log_info "Fetching origin/main in $PRO_REPO..."
    run_cmd git -C "$PRO_REPO" fetch origin main
    if [ "$DRY_RUN" = "1" ] || git -C "$PRO_REPO" rev-parse -q --verify refs/remotes/origin/main >/dev/null 2>&1; then
      base_ref="origin/main"
    fi
  fi

  log_info "Creating/resetting branch '$sync_branch' from '$base_ref'..."
  run_cmd git -C "$PRO_REPO" checkout -B "$sync_branch" "$base_ref"

  log_info "Merging upstream/main into '$sync_branch'..."
  run_cmd git -C "$PRO_REPO" merge --no-edit upstream/main

  if [ ! -x "$PRO_REPO/scripts/privacy-scan.sh" ]; then
    if [ "$DRY_RUN" = "1" ]; then
      log_info "[dry-run] Would run $PRO_REPO/scripts/privacy-scan.sh"
    else
      log_err "Missing executable $PRO_REPO/scripts/privacy-scan.sh after merge."
      exit 1
    fi
  else
    log_info "Running Vela-Pro privacy-scan.sh..."
    run_cmd "$PRO_REPO/scripts/privacy-scan.sh"
  fi

  if [ "$OPEN_PR" = "1" ]; then
    log_info "Pushing '$sync_branch' to origin and opening PR..."
    run_cmd git -C "$PRO_REPO" push -u origin "$sync_branch"
    if [ "$DRY_RUN" = "1" ]; then
      run_cmd "$GH_BIN" pr create \
        --base main \
        --head "$sync_branch" \
        --title "chore(sync): merge upstream Vela $TAG" \
        --body "Automated upstream sync from Surfire/Vela for $TAG."
    else
      (
        cd "$PRO_REPO"
        "$GH_BIN" pr create \
          --base main \
          --head "$sync_branch" \
          --title "chore(sync): merge upstream Vela $TAG" \
          --body "Automated upstream sync from Surfire/Vela for $TAG."
      )
    fi
  else
    log_info "Branch '$sync_branch' is merged and verified locally in $PRO_REPO (pass --open-pr to push and open PR)."
  fi
}

run_self_test() {
  local tmp
  tmp="$(mktemp -d "${TMPDIR:-/tmp}/vela-release-orch-test.XXXXXXXX")"
  trap 'rm -rf "${tmp:-}"' RETURN

  local bare_origin="$tmp/origin.git"
  local fake_repo="$tmp/vela"
  local mock_bin="$tmp/bin"
  local mock_log="$tmp/mock.log"
  mkdir -p "$mock_bin"
  : > "$mock_log"

  git init --bare -b main "$bare_origin" >/dev/null 2>&1
  git init -b main "$fake_repo" >/dev/null 2>&1
  git -C "$fake_repo" config user.name "Vela Test"
  git -C "$fake_repo" config user.email "test@example.com"
  git -C "$fake_repo" remote add origin "$bare_origin"

  mkdir -p "$fake_repo/scripts"
  cp "$SCRIPT_PATH" "$fake_repo/scripts/release-orchestrate.sh"
  chmod +x "$fake_repo/scripts/release-orchestrate.sh"
  cat > "$fake_repo/scripts/check-version-sync.py" <<'EOF'
#!/usr/bin/env python3
import os, sys
with open(os.environ["MOCK_LOG"], "a", encoding="utf-8") as fh:
    fh.write("VERSION_SYNC " + " ".join(sys.argv[1:]) + "\n")
EOF
  cat > "$fake_repo/scripts/privacy-scan.sh" <<'EOF'
#!/usr/bin/env bash
echo "PRIVACY_SCAN" >> "${MOCK_LOG:?}"
EOF
  chmod +x "$fake_repo/scripts/check-version-sync.py" "$fake_repo/scripts/privacy-scan.sh"

  git -C "$fake_repo" add -A
  git -C "$fake_repo" commit -m "init" >/dev/null 2>&1
  git -C "$fake_repo" push -u origin main >/dev/null 2>&1

  cat > "$mock_bin/gh" <<'EOF'
#!/usr/bin/env bash
echo "GH $*" >> "${MOCK_LOG:?}"
if [ "${1:-}" = "run" ] && [ "${2:-}" = "list" ]; then
  if printf '%s' "$*" | grep -q -- "--workflow ci.yml"; then
    default_ci='[{"status":"completed","conclusion":"success","databaseId":101,"url":"https://example.invalid/runs/101"}]'
    printf '%s\n' "${MOCK_CI_JSON:-$default_ci}"
  elif printf '%s' "$*" | grep -q -- "--workflow release.yml"; then
    printf '%s\n' "${MOCK_REL_JSON:-[]}"
  else
    printf '[]\n'
  fi
fi
EOF
  chmod +x "$mock_bin/gh"

  # 1. Preflight fails when main CI is not green.
  if MOCK_LOG="$mock_log" MOCK_CI_JSON='[{"status":"in_progress","conclusion":null,"databaseId":102}]' \
    GH_BIN="$mock_bin/gh" bash "$fake_repo/scripts/release-orchestrate.sh" preflight --tag v0.9.1-rc.1 >/dev/null 2>&1; then
    log_err "self-test expected preflight to fail when ci.yml is still in_progress"
    return 1
  fi

  # 2. Preflight fails on dirty working tree.
  printf 'dirty\n' > "$fake_repo/untracked.txt"
  if MOCK_LOG="$mock_log" GH_BIN="$mock_bin/gh" \
    bash "$fake_repo/scripts/release-orchestrate.sh" preflight --tag v0.9.1-rc.1 >/dev/null 2>&1; then
    log_err "self-test expected preflight to fail on dirty working tree"
    return 1
  fi
  rm -f "$fake_repo/untracked.txt"

  # 3. Preflight passes on clean main with green CI.
  : > "$mock_log"
  MOCK_LOG="$mock_log" GH_BIN="$mock_bin/gh" \
    bash "$fake_repo/scripts/release-orchestrate.sh" preflight --tag v0.9.1-rc.1 >/dev/null
  grep -q "VERSION_SYNC --strict --tag v0.9.1-rc.1" "$mock_log"
  grep -q "PRIVACY_SCAN" "$mock_log"

  # 4. Dry-run release does not create or push tags or dispatch workflows.
  : > "$mock_log"
  MOCK_LOG="$mock_log" GH_BIN="$mock_bin/gh" \
    bash "$fake_repo/scripts/release-orchestrate.sh" release --tag v0.9.1-rc.1 --include-macos false --dry-run >/dev/null
  if git -C "$fake_repo" rev-parse -q --verify refs/tags/v0.9.1-rc.1 >/dev/null 2>&1; then
    log_err "self-test expected --dry-run not to create local tag"
    return 1
  fi
  if grep -q "GH workflow run" "$mock_log"; then
    log_err "self-test expected --dry-run not to call gh workflow run"
    return 1
  fi

  # 5. Default release pushes tag and does NOT manually dispatch release.yml.
  : > "$mock_log"
  MOCK_LOG="$mock_log" GH_BIN="$mock_bin/gh" \
    bash "$fake_repo/scripts/release-orchestrate.sh" release --tag v0.9.1-rc.1 >/dev/null
  git -C "$fake_repo" ls-remote --exit-code --tags origin refs/tags/v0.9.1-rc.1 >/dev/null
  if grep -q "GH workflow run" "$mock_log"; then
    log_err "self-test expected default release not to double-dispatch release.yml"
    return 1
  fi

  # 6. Custom-flag release verifies remote tag, cancels duplicate push run, and dispatches release.yml.
  : > "$mock_log"
  MOCK_LOG="$mock_log" MOCK_REL_JSON='[{"databaseId":555,"status":"queued"}]' GH_BIN="$mock_bin/gh" \
    bash "$fake_repo/scripts/release-orchestrate.sh" release --tag v0.9.1-rc.2 --include-macos false --include-armv7 true >/dev/null
  git -C "$fake_repo" ls-remote --exit-code --tags origin refs/tags/v0.9.1-rc.2 >/dev/null
  grep -q "GH run cancel 555 --repo Surfire/Vela" "$mock_log"
  grep -q "GH workflow run release.yml --repo Surfire/Vela --ref v0.9.1-rc.2 -f tag=v0.9.1-rc.2 -f include_armv7=true -f include_macos=false -f include_windows=true" "$mock_log"

  # 7. sync-pro merges upstream/main, runs privacy-scan.sh, pushes sync/<tag>, and opens PR.
  local pro_origin="$tmp/pro-origin.git"
  local pro_repo="$tmp/vela-pro"
  git init --bare -b main "$pro_origin" >/dev/null 2>&1
  git clone "$bare_origin" "$pro_repo" >/dev/null 2>&1
  git -C "$pro_repo" config user.name "Vela Test"
  git -C "$pro_repo" config user.email "test@example.com"
  git -C "$pro_repo" remote rename origin upstream
  git -C "$pro_repo" remote add origin "$pro_origin"
  git -C "$pro_repo" push -u origin main >/dev/null 2>&1

  # Add a new upstream commit to merge into Vela-Pro.
  printf 'upstream change\n' > "$fake_repo/UPSTREAM.txt"
  git -C "$fake_repo" add UPSTREAM.txt
  git -C "$fake_repo" commit -m "upstream update" >/dev/null 2>&1
  git -C "$fake_repo" push origin main >/dev/null 2>&1

  : > "$mock_log"
  MOCK_LOG="$mock_log" GH_BIN="$mock_bin/gh" \
    bash "$fake_repo/scripts/release-orchestrate.sh" sync-pro --pro-repo "$pro_repo" --tag v0.9.1-rc.2 --open-pr >/dev/null
  [ -f "$pro_repo/UPSTREAM.txt" ]
  [ "$(git -C "$pro_repo" rev-parse --abbrev-ref HEAD)" = "sync/v0.9.1-rc.2" ]
  grep -q "PRIVACY_SCAN" "$mock_log"
  grep -q "GH pr create --base main --head sync/v0.9.1-rc.2" "$mock_log"

  log_info "release-orchestrate.sh self-test passed."
}

main() {
  parse_args "$@"
  if [ "$RUN_SELF_TEST" -eq 1 ]; then
    run_self_test
    return 0
  fi
  case "$SUBCMD" in
    preflight) cmd_preflight ;;
    release) cmd_release ;;
    sync-pro) cmd_sync_pro ;;
    *)
      log_err "Specify a subcommand: preflight, release, sync-pro, or --self-test."
      usage >&2
      exit 2
      ;;
  esac
}

main "$@"
