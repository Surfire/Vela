#!/usr/bin/env bash
# End-to-end Android ADB smoke test for Vela USB-C bridge & app health.
# Zero external dependencies beyond `adb` and standard POSIX utilities when live.
set -euo pipefail

SCRIPT_PATH="${BASH_SOURCE[0]}"
ADB_BIN="${ADB_BIN:-adb}"
SERIAL=""
PORT="47891"
PACKAGE="app.vela.android"
APK_PATH=""
EXPECTED_VERSION=""
SKIP_FAULT_INJECT=0
HEAL_TIMEOUT="8"
RUN_SELF_TEST=0

usage() {
  cat <<'EOF'
Usage: scripts/e2e-android-adb.sh [OPTIONS]

Verify a USB-attached Android device running Vela:
  1. Physical USB device readiness (`device` state; ignores wireless/mDNS unless --serial is set)
  2. Installed package `versionName` and `versionCode` (plus optional --expected-version)
  3. Active `adb reverse` mapping for `tcp:<port> tcp:<port>`
  4. Reverse-tunnel fault injection (`adb reverse --remove-all`) & host auto-repair verification,
     followed by background/foreground activity lifecycle check (skipped with --skip-fault-inject)
  5. Recent `logcat` fatal crash / ANR inspection (redacted summary)

Options:
  --self-test               Run fast offline self-test with a temporary mock adb shim
  --serial <serial>         Target specific Android device serial (optional)
  --port <port>             Expected adb reverse TCP port (default: 47891)
  --package <pkg>           Android application package name (default: app.vela.android)
  --apk <path>              Install/upgrade APK via `adb install -r` before checks
  --expected-version <ver>  Assert installed versionName equals <ver>
  --skip-fault-inject       Read-only mode: skip `adb reverse --remove-all` and bg/fg toggle
  --heal-timeout <sec>      Seconds to wait for UsbAdbBridgeWatcher auto-repair (default: 8)
  -h, --help                Show this help message
EOF
}

log_info() {
  printf '[vela-adb] %s\n' "$*"
}

log_err() {
  printf '[vela-adb] ERROR: %s\n' "$*" >&2
}

is_uint() {
  case "${1:-}" in
    ''|*[!0-9]*) return 1 ;;
    *) return 0 ;;
  esac
}

is_wireless_or_mdns_serial() {
  local s="$1"
  case "$s" in
    *:*|*._adb*._tcp*|adb-*._adb*) return 0 ;;
    *) return 1 ;;
  esac
}

redact_log_lines() {
  sed -E \
    -e 's/([0-9]{1,3}\.){3}[0-9]{1,3}/<ip-redacted>/g' \
    -e 's/([0-9A-Fa-f]{0,4}:){3,7}[0-9A-Fa-f]{0,4}/<ipv6-redacted>/g' \
    -e 's#/Users/[^/[:space:]]+/#/Users/<redacted>/#g' \
    -e 's#[A-Za-z]:\\Users\\[^\\[:space:]]+\\#C:\\Users\\<redacted>\\#g' \
    -e 's/(([Tt][Oo][Kk][Ee][Nn]|[Ss][Ee][Cc][Rr][Ee][Tt]|[Pp][Aa][Ss][Ss][Ww][Oo][Rr][Dd]|[Kk][Ee][Yy])[[:space:]]*[:=][[:space:]]*)[^[:space:],;]+/\1<redacted>/g'
}

parse_args() {
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --self-test)
        RUN_SELF_TEST=1
        shift
        ;;
      --serial)
        [ "$#" -ge 2 ] || { log_err "--serial requires a value"; exit 2; }
        SERIAL="$2"
        shift 2
        ;;
      --port)
        [ "$#" -ge 2 ] || { log_err "--port requires a value"; exit 2; }
        PORT="$2"
        shift 2
        ;;
      --package)
        [ "$#" -ge 2 ] || { log_err "--package requires a value"; exit 2; }
        PACKAGE="$2"
        shift 2
        ;;
      --apk)
        [ "$#" -ge 2 ] || { log_err "--apk requires a value"; exit 2; }
        APK_PATH="$2"
        shift 2
        ;;
      --expected-version)
        [ "$#" -ge 2 ] || { log_err "--expected-version requires a value"; exit 2; }
        EXPECTED_VERSION="$2"
        shift 2
        ;;
      --skip-fault-inject)
        SKIP_FAULT_INJECT=1
        shift
        ;;
      --heal-timeout)
        [ "$#" -ge 2 ] || { log_err "--heal-timeout requires a value"; exit 2; }
        HEAL_TIMEOUT="$2"
        shift 2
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

  if ! is_uint "$PORT" || [ "$PORT" -lt 1 ] || [ "$PORT" -gt 65535 ]; then
    log_err "Invalid --port value: '$PORT' (expected integer 1..65535)"
    exit 2
  fi
  if ! is_uint "$HEAL_TIMEOUT" || [ "$HEAL_TIMEOUT" -lt 1 ]; then
    log_err "Invalid --heal-timeout value: '$HEAL_TIMEOUT' (expected positive integer seconds)"
    exit 2
  fi
}

check_adb_available() {
  if [ -x "$ADB_BIN" ]; then
    return 0
  fi
  if ! command -v "$ADB_BIN" >/dev/null 2>&1; then
    log_err "adb executable not found ('$ADB_BIN'). Install Android platform-tools or set ADB_BIN."
    exit 1
  fi
}

discover_device() {
  local devices_out
  if ! devices_out="$("$ADB_BIN" devices 2>&1 | tr -d '\r')"; then
    log_err "Failed to run '$ADB_BIN devices': $devices_out"
    exit 1
  fi

  local ready_count=0
  local unauth_count=0
  local offline_count=0
  local other_count=0
  local ignored_wireless_count=0
  local selected_serial=""
  local matched_state=""

  local line dev state _rest
  while IFS= read -r line; do
    [ -n "$line" ] || continue
    case "$line" in
      "List of devices attached"*|"*"*) continue ;;
    esac
    read -r dev state _rest <<<"$line" || continue
    [ -n "${dev:-}" ] && [ -n "${state:-}" ] || continue

    if [ -n "$SERIAL" ]; then
      if [ "$dev" = "$SERIAL" ]; then
        matched_state="$state"
        break
      fi
      continue
    fi

    if is_wireless_or_mdns_serial "$dev"; then
      ignored_wireless_count=$((ignored_wireless_count + 1))
      continue
    fi

    case "$state" in
      device)
        ready_count=$((ready_count + 1))
        if [ -z "$selected_serial" ]; then
          selected_serial="$dev"
        fi
        ;;
      unauthorized)
        unauth_count=$((unauth_count + 1))
        ;;
      offline)
        offline_count=$((offline_count + 1))
        ;;
      *)
        other_count=$((other_count + 1))
        ;;
    esac
  done <<<"$devices_out"

  if [ -n "$SERIAL" ]; then
    case "$matched_state" in
      device)
        log_info "Step 1/5 PASS: Target device is online in 'device' state."
        return 0
        ;;
      unauthorized)
        log_err "Step 1/5 FAIL: Target device is 'unauthorized'. Unlock the Android device and accept the 'Allow USB debugging' prompt, then re-run."
        exit 1
        ;;
      offline)
        log_err "Step 1/5 FAIL: Target device is 'offline'. Reconnect the USB-C cable or toggle USB debugging off/on, then re-run."
        exit 1
        ;;
      "")
        log_err "Step 1/5 FAIL: Requested --serial was not found in 'adb devices'. Verify USB connection and re-run."
        exit 1
        ;;
      *)
        log_err "Step 1/5 FAIL: Target device is in unsupported state '${matched_state}'."
        exit 1
        ;;
    esac
  fi

  if [ "$ready_count" -eq 1 ]; then
    SERIAL="$selected_serial"
    log_info "Step 1/5 PASS: Auto-selected single ready physical USB device (ignored ${ignored_wireless_count} wireless/mDNS entries)."
    return 0
  fi

  if [ "$ready_count" -gt 1 ]; then
    log_err "Step 1/5 FAIL: Found ${ready_count} ready physical USB devices. Pass --serial <serial> to select one explicitly."
    exit 1
  fi

  if [ "$unauth_count" -gt 0 ]; then
    log_err "Step 1/5 FAIL: Physical USB device detected in 'unauthorized' state. Unlock the Android device and accept the 'Allow USB debugging' prompt, then re-run."
    exit 1
  fi

  if [ "$offline_count" -gt 0 ]; then
    log_err "Step 1/5 FAIL: Physical USB device detected in 'offline' state. Reconnect the USB-C cable or toggle USB debugging off/on, then re-run."
    exit 1
  fi

  if [ "$other_count" -gt 0 ]; then
    log_err "Step 1/5 FAIL: Physical USB device detected but not in 'device' state (count=${other_count}). Check device USB mode."
    exit 1
  fi

  log_err "Step 1/5 FAIL: No physical USB Android device attached (ignored ${ignored_wireless_count} wireless/mDNS entries). Connect via USB-C with USB debugging enabled, or pass --serial <serial>."
  exit 1
}

maybe_install_apk() {
  [ -n "$APK_PATH" ] || return 0
  if [ ! -f "$APK_PATH" ]; then
    log_err "APK file does not exist: $APK_PATH"
    exit 1
  fi
  log_info "Installing APK via adb install -r..."
  local install_out
  if ! install_out="$("$ADB_BIN" -s "$SERIAL" install -r "$APK_PATH" 2>&1 | tr -d '\r')"; then
    log_err "APK install failed: $install_out"
    exit 1
  fi
  if printf '%s\n' "$install_out" | grep -q 'Failure \['; then
    log_err "APK install reported failure: $install_out"
    exit 1
  fi
  log_info "APK installed successfully."
}

check_installed_package() {
  local dumpsys_out
  if ! dumpsys_out="$("$ADB_BIN" -s "$SERIAL" shell dumpsys package "$PACKAGE" 2>&1 | tr -d '\r')"; then
    log_err "Step 2/5 FAIL: Failed to query dumpsys package '${PACKAGE}'."
    exit 1
  fi

  local version_name version_code
  version_name="$(printf '%s\n' "$dumpsys_out" | sed -n -E 's/^[[:space:]]*versionName=([^[:space:]]+).*$/\1/p' | head -n 1)"
  version_code="$(printf '%s\n' "$dumpsys_out" | sed -n -E 's/^[[:space:]]*versionCode=([0-9]+).*$/\1/p' | head -n 1)"

  if [ -z "$version_name" ] || [ -z "$version_code" ]; then
    log_err "Step 2/5 FAIL: Package '${PACKAGE}' is not installed (missing versionName/versionCode in dumpsys)."
    exit 1
  fi

  if [ -n "$EXPECTED_VERSION" ] && [ "$version_name" != "$EXPECTED_VERSION" ]; then
    log_err "Step 2/5 FAIL: Installed ${PACKAGE} versionName='${version_name}' (versionCode=${version_code}) != expected '${EXPECTED_VERSION}'."
    exit 1
  fi

  log_info "Step 2/5 PASS: Package ${PACKAGE} installed (versionName=${version_name}, versionCode=${version_code})."
}

has_reverse_mapping() {
  local rev_out
  rev_out="$("$ADB_BIN" -s "$SERIAL" reverse --list 2>/dev/null | tr -d '\r')" || return 1
  printf '%s\n' "$rev_out" | grep -Eq "(^|[[:space:]])tcp:${PORT}[[:space:]]+tcp:${PORT}([[:space:]]|$)"
}

check_initial_reverse() {
  if ! has_reverse_mapping; then
    log_err "Step 3/5 FAIL: 'adb reverse --list' is missing 'tcp:${PORT} tcp:${PORT}'. Ensure Vela Host USB-C ADB bridge is running."
    exit 1
  fi
  log_info "Step 3/5 PASS: Active reverse mapping 'tcp:${PORT} tcp:${PORT}' verified."
}

check_fault_injection_and_lifecycle() {
  if [ "$SKIP_FAULT_INJECT" -eq 1 ]; then
    log_info "Step 4/5 SKIP: Read-only mode (--skip-fault-inject) active; skipped reverse drop & bg/fg toggle."
    return 0
  fi

  log_info "Step 4/5: Injecting fault via 'adb reverse --remove-all' and waiting up to ${HEAL_TIMEOUT}s for auto-repair..."
  if ! "$ADB_BIN" -s "$SERIAL" reverse --remove-all >/dev/null 2>&1; then
    log_err "Step 4/5 FAIL: 'adb reverse --remove-all' command failed."
    exit 1
  fi

  local poll_interval="${VELA_ADB_POLL_INTERVAL:-1}"
  local healed=0
  local elapsed=0
  SECONDS=0
  while :; do
    if has_reverse_mapping; then
      healed=1
      elapsed="$SECONDS"
      break
    fi
    if [ "$SECONDS" -ge "$HEAL_TIMEOUT" ]; then
      break
    fi
    sleep "$poll_interval"
  done

  if [ "$healed" -ne 1 ]; then
    log_err "Step 4/5 FAIL: Host UsbAdbBridgeWatcher did not auto-repair 'tcp:${PORT} tcp:${PORT}' within ${HEAL_TIMEOUT}s after 'adb reverse --remove-all'."
    exit 1
  fi
  log_info "Step 4/5: Reverse mapping auto-repaired in ${elapsed}s."

  # Exercise background -> foreground lifecycle intent transition.
  if ! "$ADB_BIN" -s "$SERIAL" shell input keyevent KEYCODE_HOME >/dev/null 2>&1; then
    log_err "Step 4/5 FAIL: Failed to send app to background via KEYCODE_HOME."
    exit 1
  fi

  local am_out
  if ! am_out="$("$ADB_BIN" -s "$SERIAL" shell am start -W -n "${PACKAGE}/.MainActivity" 2>&1 | tr -d '\r')"; then
    log_err "Step 4/5 FAIL: Failed to bring '${PACKAGE}/.MainActivity' back to foreground: $am_out"
    exit 1
  fi
  if printf '%s\n' "$am_out" | grep -Eiq '(^|[[:space:]])(Error:|Exception|SecurityException)'; then
    log_err "Step 4/5 FAIL: Foreground launch reported error: $(printf '%s\n' "$am_out" | head -n 5 | redact_log_lines)"
    exit 1
  fi

  if ! has_reverse_mapping; then
    log_err "Step 4/5 FAIL: Reverse mapping 'tcp:${PORT} tcp:${PORT}' disappeared after background/foreground transition."
    exit 1
  fi

  log_info "Step 4/5 PASS: Fault-injection auto-repair and background/foreground lifecycle verified."
}

check_logcat_health() {
  local logcat_out
  if ! logcat_out="$("$ADB_BIN" -s "$SERIAL" logcat -d -t 200 2>&1 | tr -d '\r')"; then
    log_err "Step 5/5 FAIL: Failed to read recent logcat output."
    exit 1
  fi

  local fatal_hits
  fatal_hits="$(
    printf '%s\n' "$logcat_out" | awk -v pkg="$PACKAGE" '
      BEGIN {
        in_fatal = 0
        buf = ""
        buf_matches_app = 0
      }
      function flush_buf() {
        if (buf != "" && buf_matches_app) {
          printf "%s", buf
        }
        buf = ""
        buf_matches_app = 0
        in_fatal = 0
      }
      {
        line = $0
        is_app = (index(line, pkg) > 0 || tolower(line) ~ /(^|[^a-z0-9_])vela([^a-z0-9_]|$)/)
        is_fatal_hdr = (line ~ /FATAL EXCEPTION/ || line ~ /ANR in / || line ~ /Fatal signal [0-9]+/ || line ~ /SIGSEGV/ || line ~ /SIGABRT/)
        is_single_fatal = (is_app && (is_fatal_hdr || line ~ /(^|[[:space:]])ANR([[:space:]:]|$)/))

        if (is_fatal_hdr) {
          flush_buf()
          in_fatal = 8
          buf = line "\n"
          if (is_app) buf_matches_app = 1
          next
        }

        if (in_fatal > 0) {
          buf = buf line "\n"
          if (is_app) buf_matches_app = 1
          in_fatal--
          if (in_fatal == 0) flush_buf()
          next
        }

        if (is_single_fatal) {
          print line
        }
      }
      END {
        flush_buf()
      }
    '
  )"

  if [ -n "$fatal_hits" ]; then
    local hit_count
    hit_count="$(printf '%s\n' "$fatal_hits" | wc -l | tr -d '[:space:]')"
    log_err "Step 5/5 FAIL: Detected fatal crash / ANR indicators for ${PACKAGE} in recent logcat (${hit_count} line(s); redacted summary below):"
    printf '%s\n' "$fatal_hits" | head -n 10 | redact_log_lines | sed 's/^/  | /' >&2
    exit 1
  fi

  log_info "Step 5/5 PASS: Recent logcat (last 200 lines) has zero fatal crash/ANR entries for ${PACKAGE}."
}

run_self_test() {
  _SELF_TEST_TMP_DIR="$(mktemp -d)"
  trap 'rm -rf "${_SELF_TEST_TMP_DIR:-}"' EXIT
  local tmp_dir="$_SELF_TEST_TMP_DIR"

  local mock_adb="$tmp_dir/mock-adb"
  local fake_apk="$tmp_dir/vela-test.apk"
  printf 'placeholder-apk\n' > "$fake_apk"

  cat > "$mock_adb" <<'MOCK_EOF'
#!/usr/bin/env bash
set -euo pipefail

STATE_DIR="${MOCK_ADB_STATE_DIR:?}"
MODE="${MOCK_ADB_MODE:-healthy}"
printf '%s\n' "$*" >> "$STATE_DIR/commands.log"

if [ "${1:-}" = "devices" ]; then
  case "$MODE" in
    unauthorized)
      printf 'List of devices attached\n'
      printf 'MOCKUSB001\tunauthorized\n'
      ;;
    offline)
      printf 'List of devices attached\n'
      printf 'MOCKUSB001\toffline\n'
      ;;
    none)
      printf 'List of devices attached\n'
      printf '203.0.113.10:5555\tdevice\n'
      ;;
    *)
      printf 'List of devices attached\n'
      printf '203.0.113.10:5555\tdevice\n'
      printf 'adb-mock._adb-tls-connect._tcp\tdevice\n'
      printf 'MOCKUSB001\tdevice\n'
      ;;
  esac
  exit 0
fi

# Strip optional -s <serial>
if [ "${1:-}" = "-s" ]; then
  shift 2
fi

case "${1:-}" in
  install)
    printf 'Performing Streamed Install\nSuccess\n'
    exit 0
    ;;
  reverse)
    case "${2:-}" in
      --list)
        if [ -f "$STATE_DIR/reverse_removed" ]; then
          if [ "$MODE" = "no_heal" ]; then
            exit 0
          fi
          polls=0
          if [ -f "$STATE_DIR/reverse_polls" ]; then
            polls="$(cat "$STATE_DIR/reverse_polls")"
          fi
          polls=$((polls + 1))
          printf '%s\n' "$polls" > "$STATE_DIR/reverse_polls"
          if [ "$polls" -lt 2 ]; then
            exit 0
          fi
          rm -f "$STATE_DIR/reverse_removed"
        fi
        printf 'host-1 tcp:47891 tcp:47891\n'
        exit 0
        ;;
      --remove-all)
        touch "$STATE_DIR/reverse_removed"
        rm -f "$STATE_DIR/reverse_polls"
        exit 0
        ;;
    esac
    ;;
  shell)
    shift
    case "${1:-}" in
      dumpsys)
        printf 'Packages:\n'
        printf '  Package [app.vela.android] (deadbeef):\n'
        printf '    versionCode=74 minSdk=29 targetSdk=35\n'
        printf '    versionName=0.7.4\n'
        exit 0
        ;;
      input)
        exit 0
        ;;
      am)
        printf 'Starting: Intent { cmp=app.vela.android/.MainActivity }\n'
        printf 'Status: ok\n'
        printf 'LaunchState: WARM\n'
        printf 'TotalTime: 18\n'
        printf 'Complete\n'
        exit 0
        ;;
    esac
    ;;
  logcat)
    if [ "$MODE" = "logcat_fatal" ]; then
      printf '01-01 00:00:01.000  1000  1000 I VelaSession: connected\n'
      printf '01-01 00:00:02.000  1000  1000 E AndroidRuntime: FATAL EXCEPTION: main\n'
      printf '01-01 00:00:02.001  1000  1000 E AndroidRuntime: Process: app.vela.android, PID: 1000 peer=198.51.100.42\n'
      printf '01-01 00:00:02.002  1000  1000 E AndroidRuntime: java.lang.IllegalStateException: synthetic crash\n'
    else
      printf '01-01 00:00:01.000  1000  1000 I VelaSession: reverse bridge active\n'
      printf '01-01 00:00:01.500  1000  1000 I VelaMainActivity: resumed cleanly\n'
    fi
    exit 0
    ;;
esac

printf 'Unsupported mock adb invocation: %s\n' "$*" >&2
exit 1
MOCK_EOF
  chmod +x "$mock_adb"

  # Case 1: Full happy path (auto-select physical USB ignoring wireless/mDNS, APK install,
  # version check, reverse fault-inject + auto-heal, bg/fg intent toggle, clean logcat).
  local s1="$tmp_dir/case1"
  mkdir -p "$s1"
  if ! ADB_BIN="$mock_adb" MOCK_ADB_STATE_DIR="$s1" MOCK_ADB_MODE="healthy" \
      VELA_ADB_POLL_INTERVAL="0.05" \
      bash "$SCRIPT_PATH" --apk "$fake_apk" --expected-version "0.7.4" --heal-timeout 3 >/dev/null; then
    log_err "self-test case 1 (happy path) FAILED unexpectedly"
    exit 1
  fi
  grep -q 'reverse --remove-all' "$s1/commands.log" || { log_err "self-test case 1 did not invoke reverse --remove-all"; exit 1; }
  grep -q 'shell input keyevent KEYCODE_HOME' "$s1/commands.log" || { log_err "self-test case 1 did not invoke KEYCODE_HOME"; exit 1; }
  grep -q 'shell am start -W -n app.vela.android/.MainActivity' "$s1/commands.log" || { log_err "self-test case 1 did not invoke am start"; exit 1; }

  # Case 2: Read-only mode (--skip-fault-inject) must NOT call reverse --remove-all or bg/fg toggle.
  local s2="$tmp_dir/case2"
  mkdir -p "$s2"
  if ! ADB_BIN="$mock_adb" MOCK_ADB_STATE_DIR="$s2" MOCK_ADB_MODE="healthy" \
      bash "$SCRIPT_PATH" --skip-fault-inject --expected-version "0.7.4" >/dev/null; then
    log_err "self-test case 2 (--skip-fault-inject) FAILED unexpectedly"
    exit 1
  fi
  if grep -q 'reverse --remove-all' "$s2/commands.log" || grep -q 'KEYCODE_HOME' "$s2/commands.log"; then
    log_err "self-test case 2 mutated state despite --skip-fault-inject"
    exit 1
  fi

  # Case 3: Intentional fatal crash in logcat MUST FAIL and redact IPs.
  local s3="$tmp_dir/case3"
  mkdir -p "$s3"
  local out3=""
  if out3="$(ADB_BIN="$mock_adb" MOCK_ADB_STATE_DIR="$s3" MOCK_ADB_MODE="logcat_fatal" \
      bash "$SCRIPT_PATH" --skip-fault-inject 2>&1)"; then
    log_err "self-test case 3 (logcat fatal crash) passed unexpectedly"
    exit 1
  fi
  if printf '%s\n' "$out3" | grep -q '198\.51\.100\.42'; then
    log_err "self-test case 3 leaked unredacted IP in logcat summary"
    exit 1
  fi
  printf '%s\n' "$out3" | grep -q '<ip-redacted>' || { log_err "self-test case 3 missing redaction marker"; exit 1; }

  # Case 4: Version mismatch MUST FAIL.
  local s4="$tmp_dir/case4"
  mkdir -p "$s4"
  if ADB_BIN="$mock_adb" MOCK_ADB_STATE_DIR="$s4" MOCK_ADB_MODE="healthy" \
      bash "$SCRIPT_PATH" --skip-fault-inject --expected-version "9.9.9" >/dev/null 2>&1; then
    log_err "self-test case 4 (version mismatch) passed unexpectedly"
    exit 1
  fi

  # Case 5: Reverse tunnel never heals within timeout MUST FAIL.
  local s5="$tmp_dir/case5"
  mkdir -p "$s5"
  if ADB_BIN="$mock_adb" MOCK_ADB_STATE_DIR="$s5" MOCK_ADB_MODE="no_heal" \
      VELA_ADB_POLL_INTERVAL="0.05" \
      bash "$SCRIPT_PATH" --heal-timeout 1 >/dev/null 2>&1; then
    log_err "self-test case 5 (heal timeout) passed unexpectedly"
    exit 1
  fi

  # Case 6: Unauthorized device MUST FAIL with actionable USB debugging guidance.
  local s6="$tmp_dir/case6"
  mkdir -p "$s6"
  local out6=""
  if out6="$(ADB_BIN="$mock_adb" MOCK_ADB_STATE_DIR="$s6" MOCK_ADB_MODE="unauthorized" \
      bash "$SCRIPT_PATH" --skip-fault-inject 2>&1)"; then
    log_err "self-test case 6 (unauthorized device) passed unexpectedly"
    exit 1
  fi
  printf '%s\n' "$out6" | grep -qi 'Allow USB debugging' || { log_err "self-test case 6 missing actionable USB debugging hint"; exit 1; }

  log_info "Self-test PASSED (6/6 cases verified: happy path, read-only skip, logcat fatal+redaction, version mismatch, heal timeout, unauthorized guidance)."
}

main() {
  parse_args "$@"
  if [ "$RUN_SELF_TEST" -eq 1 ]; then
    run_self_test
    exit 0
  fi

  check_adb_available
  discover_device
  maybe_install_apk
  check_installed_package
  check_initial_reverse
  check_fault_injection_and_lifecycle
  check_logcat_health
  log_info "ALL CHECKS PASSED."
}

main "$@"
