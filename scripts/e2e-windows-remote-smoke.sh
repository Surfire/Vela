#!/usr/bin/env bash
# Read-only Windows Host smoke test (remote via SSH or local via PowerShell).
# Verifies VelaHostService health, binary ProductVersion, process topology,
# v0.7.4 ADB privilege isolation (zero SYSTEM/Session 0 adb.exe), and rolling logs.
# Zero PII, usernames, host aliases, or IP addresses are hardcoded or printed.
set -euo pipefail

SCRIPT_PATH="${BASH_SOURCE[0]}"
SSH_BIN="${SSH_BIN:-ssh}"
MODE=""
SSH_HOST=""
EXPECTED_VERSION=""
MAX_LOG_LINES="200"
RUN_SELF_TEST=0

usage() {
  cat <<'EOF'
Usage: scripts/e2e-windows-remote-smoke.sh (--host <ssh-host> | --local-pwsh | --self-test) [OPTIONS]

Run a strictly read-only PowerShell health probe against a Windows Vela Host:
  1. VelaHostService status (Running / Stopped / NotInstalled) and ProductVersion
     of C:\Program Files\Vela\vela-win.exe and %LOCALAPPDATA%\Programs\Vela\vela-win.exe
  2. Running vela-win process topology (Service SessionId == 0 & interactive Companion SessionId > 0)
  3. v0.7.4 Privilege Isolation invariant: ZERO adb.exe processes under NT AUTHORITY\SYSTEM / Session 0
  4. Rolling log health scan (%PROGRAMDATA%\Vela\logs\ & %LOCALAPPDATA%\Vela\logs\, last 200 lines)
  5. Optional exact ProductVersion assertion (--expected-version)

Options:
  --self-test               Run fast offline self-test with temporary mock ssh/runner shims
  --host <ssh-host>         Execute read-only probe remotely over SSH (auto-detects WSL or native Windows)
  --local-pwsh              Execute read-only probe locally via Windows/WSL PowerShell
  --expected-version <ver>  Assert installed binary ProductVersion matches <ver>
  --max-log-lines <n>       Tail line count for rolling log scan (default: 200)
  -h, --help                Show this help message
EOF
}

log_info() {
  printf '[vela-win-smoke] %s\n' "$*"
}

log_err() {
  printf '[vela-win-smoke] ERROR: %s\n' "$*" >&2
}

is_uint() {
  case "${1:-}" in
    ''|*[!0-9]*) return 1 ;;
    *) return 0 ;;
  esac
}

parse_args() {
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --self-test)
        RUN_SELF_TEST=1
        shift
        ;;
      --host)
        [ "$#" -ge 2 ] || { log_err "--host requires a value"; exit 2; }
        MODE="host"
        SSH_HOST="$2"
        shift 2
        ;;
      --local-pwsh)
        MODE="local"
        shift
        ;;
      --expected-version)
        [ "$#" -ge 2 ] || { log_err "--expected-version requires a value"; exit 2; }
        EXPECTED_VERSION="$2"
        shift 2
        ;;
      --max-log-lines)
        [ "$#" -ge 2 ] || { log_err "--max-log-lines requires a value"; exit 2; }
        MAX_LOG_LINES="$2"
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

  if ! is_uint "$MAX_LOG_LINES" || [ "$MAX_LOG_LINES" -lt 1 ]; then
    log_err "Invalid --max-log-lines value: '$MAX_LOG_LINES' (expected positive integer)"
    exit 2
  fi

  if [ "$RUN_SELF_TEST" -eq 0 ] && [ -z "$MODE" ]; then
    log_err "Specify one of --host <ssh-host>, --local-pwsh, or --self-test."
    usage >&2
    exit 2
  fi
}

build_encoded_ps_probe() {
  local tail_lines="$1"
  python3 - "$tail_lines" <<'PY'
import base64
import sys

tail_lines = int(sys.argv[1])
ps_script = rf"""
$ErrorActionPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

$svc = Get-Service -Name 'VelaHostService' -ErrorAction SilentlyContinue
$svcInstalled = $null -ne $svc
$svcStatus = if ($svcInstalled) {{ $svc.Status.ToString() }} else {{ 'NotInstalled' }}

$pfExe = 'C:\Program Files\Vela\vela-win.exe'
$pfPresent = Test-Path -LiteralPath $pfExe -PathType Leaf
$pfVersion = ''
if ($pfPresent) {{
  $vi = (Get-Item -LiteralPath $pfExe -ErrorAction SilentlyContinue).VersionInfo
  if ($vi -and $vi.ProductVersion) {{ $pfVersion = $vi.ProductVersion.Trim() }}
}}

$laExe = if ($env:LOCALAPPDATA) {{ Join-Path $env:LOCALAPPDATA 'Programs\Vela\vela-win.exe' }} else {{ '' }}
$laPresent = ($laExe -ne '') -and (Test-Path -LiteralPath $laExe -PathType Leaf)
$laVersion = ''
if ($laPresent) {{
  $vi = (Get-Item -LiteralPath $laExe -ErrorAction SilentlyContinue).VersionInfo
  if ($vi -and $vi.ProductVersion) {{ $laVersion = $vi.ProductVersion.Trim() }}
}}

$effectiveVersion = if ($svcInstalled -and $pfVersion -ne '') {{
  $pfVersion
}} elseif ($laVersion -ne '') {{
  $laVersion
}} else {{
  $pfVersion
}}

$velaProcs = @(Get-CimInstance Win32_Process -Filter "Name='vela-win.exe'" -ErrorAction SilentlyContinue)
$velaSession0 = 0
$velaInteractive = 0
foreach ($p in $velaProcs) {{
  if ([int]$p.SessionId -eq 0) {{
    $velaSession0++
  }} else {{
    $velaInteractive++
  }}
}}

$adbProcs = @(Get-CimInstance Win32_Process -Filter "Name='adb.exe'" -ErrorAction SilentlyContinue)
$adbSystem = 0
$adbSession0 = 0
$adbInteractive = 0
foreach ($p in $adbProcs) {{
  $sidZero = ([int]$p.SessionId -eq 0)
  if ($sidZero) {{ $adbSession0++ }}
  $isSystem = $sidZero
  $sidInfo = Invoke-CimMethod -InputObject $p -MethodName GetOwnerSid -ErrorAction SilentlyContinue
  if ($sidInfo -and $sidInfo.Sid -eq 'S-1-5-18') {{
    $isSystem = $true
  }} else {{
    $ownInfo = Invoke-CimMethod -InputObject $p -MethodName GetOwner -ErrorAction SilentlyContinue
    if ($ownInfo -and $ownInfo.ReturnValue -eq 0) {{
      if ($ownInfo.User -ieq 'SYSTEM' -and ([string]::IsNullOrEmpty($ownInfo.Domain) -or $ownInfo.Domain -ieq 'NT AUTHORITY')) {{
        $isSystem = $true
      }}
    }}
  }}
  if ($isSystem) {{
    $adbSystem++
  }} else {{
    $adbInteractive++
  }}
}}

function Scan-VelaLogDir([string]$dirPath, [int]$maxLines) {{
  $checked = 0
  $errCount = 0
  $panicCount = 0
  if ([string]::IsNullOrEmpty($dirPath) -or -not (Test-Path -LiteralPath $dirPath -PathType Container)) {{
    return @{{ checked = 0; errors = 0; panics = 0 }}
  }}
  $target = Join-Path $dirPath 'vela-host.log'
  $files = @()
  if (Test-Path -LiteralPath $target -PathType Leaf) {{
    $files = @(Get-Item -LiteralPath $target -ErrorAction SilentlyContinue)
  }} else {{
    $files = @(Get-ChildItem -LiteralPath $dirPath -Filter '*.log' -File -ErrorAction SilentlyContinue | Where-Object {{ $_.Name -notlike '*.prev.log' }} | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1)
  }}
  foreach ($f in $files) {{
    $checked++
    $lines = @(Get-Content -LiteralPath $f.FullName -Tail $maxLines -ErrorAction SilentlyContinue)
    foreach ($line in $lines) {{
      if ($line -cmatch '(^|[\s\[|])ERROR([\s\]|:]|$)') {{
        $errCount++
      }}
      if (($line -cmatch '(^|[\s\[|])PANIC([\s\]|:]|$)') -or ($line -imatch '\bpanicked at\b')) {{
        $panicCount++
      }}
    }}
  }}
  return @{{ checked = $checked; errors = $errCount; panics = $panicCount }}
}}

$pdLogDir = if ($env:ProgramData) {{ Join-Path $env:ProgramData 'Vela\logs' }} else {{ '' }}
$laLogDir = if ($env:LOCALAPPDATA) {{ Join-Path $env:LOCALAPPDATA 'Vela\logs' }} else {{ '' }}
$pdScan = Scan-VelaLogDir $pdLogDir {tail_lines}
$laScan = Scan-VelaLogDir $laLogDir {tail_lines}

$result = [ordered]@{{
  service = [ordered]@{{
    name = 'VelaHostService'
    status = $svcStatus
    installed = [bool]$svcInstalled
  }}
  binaries = [ordered]@{{
    program_files_present = [bool]$pfPresent
    program_files_version = $pfVersion
    local_app_data_present = [bool]$laPresent
    local_app_data_version = $laVersion
    effective_version = $effectiveVersion
  }}
  vela_processes = [ordered]@{{
    total = [int]$velaProcs.Count
    session0_count = [int]$velaSession0
    interactive_count = [int]$velaInteractive
  }}
  adb_processes = [ordered]@{{
    total = [int]$adbProcs.Count
    system_count = [int]$adbSystem
    session0_count = [int]$adbSession0
    interactive_count = [int]$adbInteractive
  }}
  logs = [ordered]@{{
    program_data_files_checked = [int]$pdScan.checked
    local_app_data_files_checked = [int]$laScan.checked
    tail_lines = [int]{tail_lines}
    error_count = [int]($pdScan.errors + $laScan.errors)
    panic_count = [int]($pdScan.panics + $laScan.panics)
  }}
}}
$result | ConvertTo-Json -Compress -Depth 5
""".strip()

encoded = base64.b64encode(ps_script.encode("utf-16le")).decode("ascii")
sys.stdout.write(encoded)
PY
}

run_probe_command() {
  local ps_enc="$1"

  if [ -n "${VELA_SMOKE_RUNNER:-}" ]; then
    "$VELA_SMOKE_RUNNER" "$MODE" "$ps_enc"
    return $?
  fi

  if [ "$MODE" = "local" ]; then
    local pwsh_bin=""
    if [ -x "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe" ]; then
      pwsh_bin="/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe"
    elif command -v pwsh.exe >/dev/null 2>&1; then
      pwsh_bin="$(command -v pwsh.exe)"
    elif command -v powershell.exe >/dev/null 2>&1; then
      pwsh_bin="$(command -v powershell.exe)"
    elif command -v pwsh >/dev/null 2>&1; then
      pwsh_bin="$(command -v pwsh)"
    else
      log_err "No local PowerShell binary found (checked WSL powershell.exe, pwsh.exe, powershell.exe, pwsh)."
      return 1
    fi
    "$pwsh_bin" -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand "$ps_enc"
    return $?
  fi

  if [ "$MODE" = "host" ]; then
    if [ ! -x "$SSH_BIN" ] && ! command -v "$SSH_BIN" >/dev/null 2>&1; then
      log_err "ssh binary not found ('$SSH_BIN')."
      return 1
    fi

    # Try POSIX/WSL shell discovery first (handles WSL remote hosts where /mnt/c is not in default SSH PATH).
    local remote_posix_cmd
    remote_posix_cmd="if [ -x /mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe ]; then /mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand ${ps_enc}; elif command -v powershell.exe >/dev/null 2>&1; then powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand ${ps_enc}; elif command -v pwsh >/dev/null 2>&1; then pwsh -NoProfile -NonInteractive -EncodedCommand ${ps_enc}; else exit 127; fi"

    local out="" rc=0
    set +e
    out="$("$SSH_BIN" -o BatchMode=yes -o ConnectTimeout=10 "$SSH_HOST" "$remote_posix_cmd" 2>/dev/null)"
    rc=$?
    set -e
    if [ "$rc" -eq 0 ] && [ -n "$out" ]; then
      printf '%s\n' "$out"
      return 0
    fi
    if [ "$rc" -eq 255 ]; then
      log_err "SSH transport failed (exit 255) connecting to remote host."
      return 1
    fi

    # Fallback for native Windows OpenSSH servers whose default shell is cmd.exe or powershell.exe.
    set +e
    out="$("$SSH_BIN" -o BatchMode=yes -o ConnectTimeout=10 "$SSH_HOST" "powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand ${ps_enc}" 2>/dev/null)"
    rc=$?
    set -e
    if [ "$rc" -eq 0 ] && [ -n "$out" ]; then
      printf '%s\n' "$out"
      return 0
    fi
    if [ "$rc" -eq 255 ]; then
      log_err "SSH transport failed (exit 255) connecting to remote host."
      return 1
    fi

    "$SSH_BIN" -o BatchMode=yes -o ConnectTimeout=10 "$SSH_HOST" "pwsh -NoProfile -NonInteractive -EncodedCommand ${ps_enc}"
    return $?
  fi

  log_err "Unsupported execution mode: '$MODE'"
  return 1
}

evaluate_probe_json() {
  local raw_json="$1"
  VELA_PROBE_RAW_JSON="$raw_json" python3 - "$EXPECTED_VERSION" <<'PY'
import json
import os
import re
import sys

expected_version = sys.argv[1].strip()
raw = os.environ.get("VELA_PROBE_RAW_JSON", "").lstrip("\ufeff").strip()

# Extract JSON object even if remote shell emitted non-JSON lines around it.
payload = None
for line in reversed(raw.splitlines()):
    candidate = line.strip()
    if candidate.startswith("{") and candidate.endswith("}"):
        try:
            payload = json.loads(candidate)
            break
        except json.JSONDecodeError:
            pass
if payload is None:
    start = raw.find("{")
    end = raw.rfind("}")
    if start != -1 and end > start:
        try:
            payload = json.loads(raw[start : end + 1])
        except json.JSONDecodeError:
            payload = None

if not isinstance(payload, dict):
    print("[vela-win-smoke] ERROR: Probe did not return valid JSON payload.", file=sys.stderr)
    sys.exit(1)

def sanitize_token(val: object) -> str:
    s = str(val or "").strip()
    s = re.sub(r"([0-9]{1,3}\.){3}[0-9]{1,3}", "<ip-redacted>", s)
    s = re.sub(r"[A-Za-z]:\\Users\\[^\\\s]+\\", r"C:\\Users\\<redacted>\\", s)
    s = re.sub(r"/Users/[^/\s]+/", "/Users/<redacted>/", s)
    return s

svc = payload.get("service") or {}
bins = payload.get("binaries") or {}
vproc = payload.get("vela_processes") or {}
adb = payload.get("adb_processes") or {}
logs = payload.get("logs") or {}

svc_status = sanitize_token(svc.get("status") or "Unknown")
svc_installed = bool(svc.get("installed")) or (svc_status != "NotInstalled")

pf_present = bool(bins.get("program_files_present"))
pf_version = sanitize_token(bins.get("program_files_version"))
la_present = bool(bins.get("local_app_data_present"))
la_version = sanitize_token(bins.get("local_app_data_version"))
eff_version = sanitize_token(bins.get("effective_version"))

vela_total = int(vproc.get("total") or 0)
vela_s0 = int(vproc.get("session0_count") or 0)
vela_inter = int(vproc.get("interactive_count") or 0)

adb_total = int(adb.get("total") or 0)
adb_sys = int(adb.get("system_count") or 0)
adb_s0 = int(adb.get("session0_count") or 0)
adb_inter = int(adb.get("interactive_count") or 0)

pd_logs = int(logs.get("program_data_files_checked") or 0)
la_logs = int(logs.get("local_app_data_files_checked") or 0)
tail_lines = int(logs.get("tail_lines") or 200)
err_count = int(logs.get("error_count") or 0)
panic_count = int(logs.get("panic_count") or 0)

print(
    f"[vela-win-smoke] Service: name=VelaHostService status={svc_status} installed={svc_installed}"
)
print(
    f"[vela-win-smoke] Binaries: program_files={pf_present}({pf_version or 'n/a'}) "
    f"local_app_data={la_present}({la_version or 'n/a'}) effective_version={eff_version or 'n/a'}"
)
print(
    f"[vela-win-smoke] Processes: vela_total={vela_total} session0={vela_s0} interactive={vela_inter}"
)
print(
    f"[vela-win-smoke] ADB Isolation: adb_total={adb_total} system={adb_sys} session0={adb_s0} interactive={adb_inter}"
)
print(
    f"[vela-win-smoke] Logs (tail={tail_lines}): program_data_files={pd_logs} "
    f"local_app_data_files={la_logs} errors={err_count} panics={panic_count}"
)

failures = []

# 1. Service & binary presence
if svc_installed:
    if svc_status != "Running":
        failures.append(f"VelaHostService is installed but status is '{svc_status}' (expected 'Running').")
    if not pf_present:
        failures.append("VelaHostService is installed but staged Program Files binary is missing.")
else:
    if not (pf_present or la_present):
        failures.append("No installed vela-win.exe binary found in Program Files or LocalAppData.")

# 2. Process topology
if svc_installed:
    if vela_s0 < 1:
        failures.append("Service mode installed but no Session 0 vela-win.exe service process is running.")
    if vela_inter < 1:
        failures.append("Service mode installed but no interactive user Companion vela-win.exe (SessionId > 0) is running.")
else:
    if vela_inter < 1:
        failures.append("Standalone desktop mode detected but no interactive vela-win.exe (SessionId > 0) is running.")

# 3. v0.7.4 Privilege Isolation invariant
if adb_sys > 0 or adb_s0 > 0:
    failures.append(
        f"PRIVILEGE ISOLATION VIOLATION (v0.7.4): detected adb.exe under NT AUTHORITY\\SYSTEM "
        f"(system_count={adb_sys}, session0_count={adb_s0}). adb.exe MUST run only in an interactive user session."
    )

# 4. Rolling log health
if err_count > 0 or panic_count > 0:
    failures.append(
        f"Rolling log health scan detected errors in last {tail_lines} lines "
        f"(error_count={err_count}, panic_count={panic_count})."
    )

# 5. Optional exact ProductVersion match
if expected_version:
    if eff_version != expected_version:
        failures.append(
            f"Installed effective ProductVersion='{eff_version or 'missing'}' != expected '{expected_version}'."
        )
    if pf_present and pf_version != expected_version:
        failures.append(
            f"Program Files ProductVersion='{pf_version or 'missing'}' != expected '{expected_version}'."
        )
    if la_present and la_version != expected_version:
        failures.append(
            f"LocalAppData ProductVersion='{la_version or 'missing'}' != expected '{expected_version}'."
        )

if failures:
    for item in failures:
        print(f"[vela-win-smoke] FAIL: {item}", file=sys.stderr)
    sys.exit(1)

print("[vela-win-smoke] ALL CHECKS PASSED.")
PY
}

run_self_test() {
  _SELF_TEST_TMP_DIR="$(mktemp -d)"
  trap 'rm -rf "${_SELF_TEST_TMP_DIR:-}"' EXIT
  local tmp_dir="$_SELF_TEST_TMP_DIR"

  # Verify encoded PowerShell probe decodes cleanly and contains expected read-only invariants.
  local encoded_probe
  encoded_probe="$(build_encoded_ps_probe 200)"
  python3 - "$encoded_probe" <<'PY'
import base64
import sys

decoded = base64.b64decode(sys.argv[1]).decode("utf-16le")
required_tokens = [
    "VelaHostService",
    "Win32_Process",
    "Name='adb.exe'",
    "S-1-5-18",
    "NT AUTHORITY",
    "ProgramData",
    "LOCALAPPDATA",
    "ProductVersion",
]
for tok in required_tokens:
    assert tok in decoded, f"Encoded PowerShell probe missing token: {tok}"
PY

  local mock_ssh="$tmp_dir/mock-ssh"
  cat > "$mock_ssh" <<'MOCK_SSH_EOF'
#!/usr/bin/env bash
set -euo pipefail
STATE_DIR="${MOCK_WIN_STATE_DIR:?}"
printf '%s\n' "$*" >> "$STATE_DIR/ssh.log"
if [ "${MOCK_SSH_MODE:-posix}" = "native_cmd" ]; then
  case "$*" in
    *"if [ -x"*)
      printf "'[' is not recognized as an internal or external command\n" >&2
      exit 1
      ;;
  esac
fi
cat "$STATE_DIR/payload.json"
MOCK_SSH_EOF
  chmod +x "$mock_ssh"

  local mock_runner="$tmp_dir/mock-runner"
  cat > "$mock_runner" <<'MOCK_RUN_EOF'
#!/usr/bin/env bash
set -euo pipefail
STATE_DIR="${MOCK_WIN_STATE_DIR:?}"
printf '%s\n' "$1" >> "$STATE_DIR/runner.log"
cat "$STATE_DIR/payload.json"
MOCK_RUN_EOF
  chmod +x "$mock_runner"

  run_case() {
    local name="$1"
    local expect_ok="$2"
    local use_ssh="$3"
    local payload="$4"
    local expect_substr="${5:-}"
    local extra_arg="${6:-}"
    local extra_val="${7:-}"

    local case_dir="$tmp_dir/$name"
    mkdir -p "$case_dir"
    printf '%s\n' "$payload" > "$case_dir/payload.json"

    local out="" rc=0
    set +e
    if [ "$use_ssh" = "ssh" ] || [ "$use_ssh" = "ssh_native" ]; then
      local ssh_mode="posix"
      [ "$use_ssh" = "ssh_native" ] && ssh_mode="native_cmd"
      if [ -n "$extra_arg" ]; then
        out="$(SSH_BIN="$mock_ssh" MOCK_SSH_MODE="$ssh_mode" MOCK_WIN_STATE_DIR="$case_dir" bash "$SCRIPT_PATH" --host mock-win-host "$extra_arg" "$extra_val" 2>&1)"
      else
        out="$(SSH_BIN="$mock_ssh" MOCK_SSH_MODE="$ssh_mode" MOCK_WIN_STATE_DIR="$case_dir" bash "$SCRIPT_PATH" --host mock-win-host 2>&1)"
      fi
      rc=$?
    else
      if [ -n "$extra_arg" ]; then
        out="$(VELA_SMOKE_RUNNER="$mock_runner" MOCK_WIN_STATE_DIR="$case_dir" bash "$SCRIPT_PATH" --local-pwsh "$extra_arg" "$extra_val" 2>&1)"
      else
        out="$(VELA_SMOKE_RUNNER="$mock_runner" MOCK_WIN_STATE_DIR="$case_dir" bash "$SCRIPT_PATH" --local-pwsh 2>&1)"
      fi
      rc=$?
    fi
    set -e

    if [ "$expect_ok" = "pass" ] && [ "$rc" -ne 0 ]; then
      log_err "self-test '$name' FAILED unexpectedly (rc=$rc): $out"
      exit 1
    fi
    if [ "$expect_ok" = "fail" ] && [ "$rc" -eq 0 ]; then
      log_err "self-test '$name' PASSED unexpectedly: $out"
      exit 1
    fi
    if [ -n "$expect_substr" ] && ! printf '%s\n' "$out" | grep -Fq "$expect_substr"; then
      log_err "self-test '$name' output missing expected message '${expect_substr}': $out"
      exit 1
    fi
    if [ "$use_ssh" = "ssh" ] || [ "$use_ssh" = "ssh_native" ]; then
      grep -q -- '-o BatchMode=yes -o ConnectTimeout=10 mock-win-host' "$case_dir/ssh.log" || {
        log_err "self-test '$name' missing expected SSH BatchMode/ConnectTimeout flags"
        exit 1
      }
    fi
    if [ "$use_ssh" = "ssh_native" ]; then
      grep -q -- 'powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand' "$case_dir/ssh.log" || {
        log_err "self-test '$name' did not fall back to native Windows powershell.exe over SSH"
        exit 1
      }
    fi
  }

  # 1. Healthy service mode over SSH (WSL/POSIX remote shell, with exact version check)
  run_case "healthy_service_ssh" "pass" "ssh" \
    '{"service":{"name":"VelaHostService","status":"Running","installed":true},"binaries":{"program_files_present":true,"program_files_version":"0.7.4","local_app_data_present":true,"local_app_data_version":"0.7.4","effective_version":"0.7.4"},"vela_processes":{"total":3,"session0_count":1,"interactive_count":2},"adb_processes":{"total":1,"system_count":0,"session0_count":0,"interactive_count":1},"logs":{"program_data_files_checked":1,"local_app_data_files_checked":1,"tail_lines":200,"error_count":0,"panic_count":0}}' \
    "ALL CHECKS PASSED" "--expected-version" "0.7.4"

  # 2. Healthy service mode over native Windows OpenSSH (cmd.exe fallback to powershell.exe)
  run_case "healthy_service_ssh_native" "pass" "ssh_native" \
    '{"service":{"name":"VelaHostService","status":"Running","installed":true},"binaries":{"program_files_present":true,"program_files_version":"0.7.4","local_app_data_present":true,"local_app_data_version":"0.7.4","effective_version":"0.7.4"},"vela_processes":{"total":3,"session0_count":1,"interactive_count":2},"adb_processes":{"total":1,"system_count":0,"session0_count":0,"interactive_count":1},"logs":{"program_data_files_checked":1,"local_app_data_files_checked":1,"tail_lines":200,"error_count":0,"panic_count":0}}' \
    "ALL CHECKS PASSED" "--expected-version" "0.7.4"

  # 3. Healthy standalone desktop mode via local runner
  run_case "healthy_standalone_local" "pass" "runner" \
    '{"service":{"name":"VelaHostService","status":"NotInstalled","installed":false},"binaries":{"program_files_present":false,"program_files_version":"","local_app_data_present":true,"local_app_data_version":"0.7.4","effective_version":"0.7.4"},"vela_processes":{"total":1,"session0_count":0,"interactive_count":1},"adb_processes":{"total":0,"system_count":0,"session0_count":0,"interactive_count":0},"logs":{"program_data_files_checked":0,"local_app_data_files_checked":1,"tail_lines":200,"error_count":0,"panic_count":0}}' \
    "ALL CHECKS PASSED" "--expected-version" "0.7.4"

  # 4. Unhealthy: adb.exe running under NT AUTHORITY\SYSTEM (Session 0)
  run_case "unhealthy_adb_system_s0" "fail" "runner" \
    '{"service":{"name":"VelaHostService","status":"Running","installed":true},"binaries":{"program_files_present":true,"program_files_version":"0.7.4","local_app_data_present":true,"local_app_data_version":"0.7.4","effective_version":"0.7.4"},"vela_processes":{"total":2,"session0_count":1,"interactive_count":1},"adb_processes":{"total":1,"system_count":1,"session0_count":1,"interactive_count":0},"logs":{"program_data_files_checked":1,"local_app_data_files_checked":1,"tail_lines":200,"error_count":0,"panic_count":0}}' \
    "PRIVILEGE ISOLATION VIOLATION"

  # 5. Unhealthy: adb.exe running under NT AUTHORITY\SYSTEM in Session 1 (session-agent leak)
  run_case "unhealthy_adb_system_s1" "fail" "runner" \
    '{"service":{"name":"VelaHostService","status":"Running","installed":true},"binaries":{"program_files_present":true,"program_files_version":"0.7.4","local_app_data_present":true,"local_app_data_version":"0.7.4","effective_version":"0.7.4"},"vela_processes":{"total":2,"session0_count":1,"interactive_count":1},"adb_processes":{"total":1,"system_count":1,"session0_count":0,"interactive_count":0},"logs":{"program_data_files_checked":1,"local_app_data_files_checked":1,"tail_lines":200,"error_count":0,"panic_count":0}}' \
    "PRIVILEGE ISOLATION VIOLATION"

  # 6. Unhealthy: VelaHostService is Stopped
  run_case "unhealthy_service_stopped" "fail" "ssh" \
    '{"service":{"name":"VelaHostService","status":"Stopped","installed":true},"binaries":{"program_files_present":true,"program_files_version":"0.7.4","local_app_data_present":true,"local_app_data_version":"0.7.4","effective_version":"0.7.4"},"vela_processes":{"total":1,"session0_count":0,"interactive_count":1},"adb_processes":{"total":0,"system_count":0,"session0_count":0,"interactive_count":0},"logs":{"program_data_files_checked":1,"local_app_data_files_checked":1,"tail_lines":200,"error_count":0,"panic_count":0}}' \
    "status is 'Stopped'"

  # 7. Unhealthy: Service running but interactive Companion missing
  run_case "unhealthy_missing_companion" "fail" "runner" \
    '{"service":{"name":"VelaHostService","status":"Running","installed":true},"binaries":{"program_files_present":true,"program_files_version":"0.7.4","local_app_data_present":true,"local_app_data_version":"0.7.4","effective_version":"0.7.4"},"vela_processes":{"total":1,"session0_count":1,"interactive_count":0},"adb_processes":{"total":0,"system_count":0,"session0_count":0,"interactive_count":0},"logs":{"program_data_files_checked":1,"local_app_data_files_checked":1,"tail_lines":200,"error_count":0,"panic_count":0}}' \
    "no interactive user Companion"

  # 8. Unhealthy: Rolling log has ERROR/PANIC lines
  run_case "unhealthy_rolling_log_errors" "fail" "runner" \
    '{"service":{"name":"VelaHostService","status":"Running","installed":true},"binaries":{"program_files_present":true,"program_files_version":"0.7.4","local_app_data_present":true,"local_app_data_version":"0.7.4","effective_version":"0.7.4"},"vela_processes":{"total":2,"session0_count":1,"interactive_count":1},"adb_processes":{"total":0,"system_count":0,"session0_count":0,"interactive_count":0},"logs":{"program_data_files_checked":1,"local_app_data_files_checked":1,"tail_lines":200,"error_count":2,"panic_count":1}}' \
    "Rolling log health scan detected errors"

  # 9. Unhealthy: ProductVersion mismatch
  run_case "unhealthy_version_mismatch" "fail" "runner" \
    '{"service":{"name":"VelaHostService","status":"Running","installed":true},"binaries":{"program_files_present":true,"program_files_version":"0.7.4","local_app_data_present":true,"local_app_data_version":"0.7.4","effective_version":"0.7.4"},"vela_processes":{"total":2,"session0_count":1,"interactive_count":1},"adb_processes":{"total":0,"system_count":0,"session0_count":0,"interactive_count":0},"logs":{"program_data_files_checked":1,"local_app_data_files_checked":1,"tail_lines":200,"error_count":0,"panic_count":0}}' \
    "!= expected '0.7.5'" "--expected-version" "0.7.5"

  log_info "Self-test PASSED (9/9 cases + encoded probe integrity verified)."
}

main() {
  parse_args "$@"
  if [ "$RUN_SELF_TEST" -eq 1 ]; then
    run_self_test
    exit 0
  fi

  local ps_enc raw_json
  ps_enc="$(build_encoded_ps_probe "$MAX_LOG_LINES")"
  if ! raw_json="$(run_probe_command "$ps_enc")"; then
    log_err "Failed to execute Windows read-only PowerShell probe."
    exit 1
  fi
  evaluate_probe_json "$raw_json"
}

main "$@"
