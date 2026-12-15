//! Zero-overhead plug-and-play Windows USB-C ADB reverse bridge watcher.
//!
//! Only runs in interactive user desktop processes (`!LocalSystem`); `VelaHostService`'s
//! `LocalSystem` `--session-agent` delegates USB ADB ownership to the logged-in user's
//! Service Companion process so `adb.exe` uses the interactive user's `.android\adbkey` and
//! `PATH` without conflicting with the user's `adb server` or executing user-writable binaries
//! as `NT AUTHORITY\SYSTEM`.
//!
//! Locates `adb.exe` on startup; if not installed, logs once and exits immediately with zero
//! background threads and zero CPU usage. When present, polls every 3 seconds with
//! `CREATE_NO_WINDOW` so no console flashes, verifying `adb -s <serial> reverse --list` for
//! every ready physical USB Android device and activating or auto-repairing
//! `adb -s <serial> reverse tcp:47891 tcp:47891` whenever a rule is missing or dropped while
//! ignoring wireless TCP/mDNS serials.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tracing::{info, warn};

pub const DEFAULT_USB_BRIDGE_PORT: u16 = vela_transport::DEFAULT_USB_BRIDGE_PORT;
const POLL_INTERVAL: Duration = Duration::from_secs(3);

/// Physical USB Android devices parsed from `adb devices`, grouped by ADB state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdbDeviceInventory {
    pub ready_usb_serials: Vec<String>,
    pub unauthorized_usb_serials: Vec<String>,
    pub offline_usb_serials: Vec<String>,
}

/// Returns `true` iff `adb -s <serial> reverse --list` stdout contains an exact
/// `tcp:<bridge_port> tcp:<bridge_port>` mapping on any non-empty line.
pub fn reverse_list_has_port(output: &str, bridge_port: u16) -> bool {
    let port_spec = format!("tcp:{bridge_port}");
    output.lines().any(|raw_line| {
        let tokens: Vec<&str> = raw_line.split_whitespace().collect();
        tokens
            .windows(2)
            .any(|w| w[0] == port_spec && w[1] == port_spec)
    })
}

/// Parses `adb devices` stdout into physical USB device serials grouped by state
/// (`device`, `unauthorized`, `offline`), filtering out wireless `ip:port` and mDNS TLS serials.
pub fn parse_usb_device_inventory(output: &str) -> AdbDeviceInventory {
    let mut inventory = AdbDeviceInventory::default();
    let mut seen_ready = HashSet::new();
    let mut seen_unauthorized = HashSet::new();
    let mut seen_offline = HashSet::new();

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("List of devices") || line.starts_with('*') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(serial) = parts.next() else {
            continue;
        };
        let Some(state) = parts.next() else {
            continue;
        };
        if serial.contains(':') || serial.contains("._adb-tls-connect._tcp") {
            continue;
        }
        match state {
            "device" if seen_ready.insert(serial.to_string()) => {
                inventory.ready_usb_serials.push(serial.to_string());
            }
            "unauthorized" if seen_unauthorized.insert(serial.to_string()) => {
                inventory.unauthorized_usb_serials.push(serial.to_string());
            }
            "offline" if seen_offline.insert(serial.to_string()) => {
                inventory.offline_usb_serials.push(serial.to_string());
            }
            _ => {}
        }
    }
    inventory
}

/// Parses `adb devices` stdout into connected physical USB serials, skipping offline/unauthorized
/// devices and wireless `ip:port` or mDNS TLS serials.
pub fn parse_usb_device_serials(output: &str) -> Vec<String> {
    parse_usb_device_inventory(output).ready_usb_serials
}

/// Returns `true` only when the current process runs in an interactive user context.
/// Under `LocalSystem` (`VelaHostService --session-agent`), the interactive user's Service
/// Companion process owns `adb reverse` to avoid `systemprofile` `adbkey` / `adb server`
/// conflicts and never execute user-writable binaries as `SYSTEM`.
pub fn should_start_watcher_in_process(is_running_as_system: bool) -> bool {
    !is_running_as_system
}

/// Candidate installation paths for `adb.exe` on Windows hosts.
pub fn standard_adb_candidates(
    local_app_data: Option<&str>,
    user_profile: Option<&str>,
    program_files: Option<&str>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(local) = local_app_data
        && !local.trim().is_empty()
    {
        out.push(
            PathBuf::from(local)
                .join("Android")
                .join("Sdk")
                .join("platform-tools")
                .join("adb.exe"),
        );
    }
    if let Some(profile) = user_profile
        && !profile.trim().is_empty()
    {
        out.push(
            PathBuf::from(profile)
                .join("platform-tools")
                .join("adb.exe"),
        );
        out.push(
            PathBuf::from(profile)
                .join("scoop")
                .join("shims")
                .join("adb.exe"),
        );
    }
    out.push(PathBuf::from(r"C:\platform-tools\adb.exe"));
    if let Some(pf) = program_files
        && !pf.trim().is_empty()
    {
        out.push(
            PathBuf::from(pf)
                .join("Android")
                .join("platform-tools")
                .join("adb.exe"),
        );
    }
    out
}

/// Finds an installed `adb.exe` on PATH or standard Windows Android SDK locations.
pub fn find_adb_executable() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        let exe_name = if cfg!(windows) { "adb.exe" } else { "adb" };
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let local = std::env::var("LOCALAPPDATA").ok();
    let profile = std::env::var("USERPROFILE").ok();
    let pf = std::env::var("ProgramFiles").ok();
    standard_adb_candidates(local.as_deref(), profile.as_deref(), pf.as_deref())
        .into_iter()
        .find(|p| p.is_file())
}

/// Handle for the background USB-C ADB reverse watcher.
pub struct UsbAdbBridgeWatcher {
    running: Arc<AtomicBool>,
}

impl UsbAdbBridgeWatcher {
    /// Starts the watcher in interactive user processes when `adb` is installed.
    /// Returns immediately with zero background threads when running as `LocalSystem` or when
    /// `adb.exe` is not installed.
    pub fn start(bridge_port: u16) -> Self {
        let running = Arc::new(AtomicBool::new(false));
        if !should_start_watcher_in_process(crate::service::is_running_as_system()) {
            info!(
                "Skipping USB-C ADB bridge watcher in LocalSystem session-agent; interactive user desktop companion owns adb reverse to avoid systemprofile adbkey and adb server conflicts"
            );
            return Self { running };
        }

        let Some(initial_adb) = find_adb_executable() else {
            info!("USB-C ADB bridge inactive: adb.exe not found on PATH or standard SDK locations");
            return Self { running };
        };

        info!(
            "Starting USB-C ADB reverse bridge watcher (port=tcp:{bridge_port}, adb={})",
            initial_adb.display()
        );
        running.store(true, Ordering::SeqCst);
        let flag = Arc::clone(&running);
        let _ = std::thread::Builder::new()
            .name("vela-win-usb-adb".to_string())
            .spawn(move || {
                poll_loop(&flag, initial_adb, bridge_port);
                flag.store(false, Ordering::SeqCst);
            });
        Self { running }
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }
}

impl Drop for UsbAdbBridgeWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Default)]
struct PollState {
    active_serials: HashSet<String>,
    last_unauthorized: Vec<String>,
    last_offline: Vec<String>,
    last_devices_err: Option<String>,
    last_reverse_errors: HashMap<String, String>,
}

fn run_adb_hidden(adb_path: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = std::process::Command::new(adb_path);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd
        .output()
        .map_err(|err| format!("failed to spawn {}: {err}", adb_path.display()))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !output.status.success() {
        let detail = if !stderr.is_empty() {
            stderr
        } else {
            let trimmed_out = stdout.trim();
            if !trimmed_out.is_empty() {
                trimmed_out.to_string()
            } else {
                format!("exit status {}", output.status)
            }
        };
        return Err(detail);
    }
    Ok(stdout)
}

fn poll_once_with<F>(
    state: &mut PollState,
    bridge_port: u16,
    still_running: impl Fn() -> bool,
    mut run_adb: F,
) where
    F: FnMut(&[&str]) -> Result<String, String>,
{
    let port_spec = format!("tcp:{bridge_port}");
    let stdout = match run_adb(&["devices"]) {
        Ok(out) => {
            state.last_devices_err = None;
            out
        }
        Err(err) => {
            if state.last_devices_err.as_deref() != Some(err.as_str()) {
                warn!("USB-C ADB bridge poll failed (`adb devices`): {err}");
                state.last_devices_err = Some(err);
            }
            return;
        }
    };

    let inventory = parse_usb_device_inventory(&stdout);

    let mut unauthorized = inventory.unauthorized_usb_serials;
    unauthorized.sort();
    if unauthorized != state.last_unauthorized {
        if !unauthorized.is_empty() {
            warn!(
                "USB Android device detected in 'unauthorized' state ({}); accept the USB debugging prompt on the device",
                unauthorized.join(", ")
            );
        }
        state.last_unauthorized = unauthorized;
    }

    let mut offline = inventory.offline_usb_serials;
    offline.sort();
    if offline != state.last_offline {
        if !offline.is_empty() {
            warn!(
                "USB Android device detected in 'offline' state ({}); reconnect the USB cable or toggle USB debugging on the device",
                offline.join(", ")
            );
        }
        state.last_offline = offline;
    }

    let mut ready = inventory.ready_usb_serials;
    ready.sort();
    let ready_set: HashSet<String> = ready.iter().cloned().collect();
    state.active_serials.retain(|s| ready_set.contains(s));
    state
        .last_reverse_errors
        .retain(|s, _| ready_set.contains(s));

    for serial in ready {
        if !still_running() {
            return;
        }

        match run_adb(&["-s", &serial, "reverse", "--list"]) {
            Ok(list_out) if reverse_list_has_port(&list_out, bridge_port) => {
                state.active_serials.insert(serial.clone());
                state.last_reverse_errors.remove(&serial);
                continue;
            }
            Ok(_) => {
                // Rule is missing: either newly attached or dropped by adbd/USB glitch.
            }
            Err(err) => {
                let err_key = format!("list:{err}");
                if state.last_reverse_errors.get(&serial).map(String::as_str)
                    != Some(err_key.as_str())
                {
                    warn!("USB-C ADB reverse probe failed (`reverse --list`) for {serial}: {err}");
                    state.last_reverse_errors.insert(serial.clone(), err_key);
                }
                continue;
            }
        }

        let was_active = state.active_serials.contains(&serial);
        match run_adb(&["-s", &serial, "reverse", &port_spec, &port_spec]) {
            Ok(_) => {
                state.active_serials.insert(serial.clone());
                state.last_reverse_errors.remove(&serial);
                if was_active {
                    info!(
                        "Re-activated dropped USB-C ADB reverse bridge ({port_spec}) for attached Android device ({serial})"
                    );
                } else {
                    info!(
                        "Activated USB-C ADB reverse bridge ({port_spec}) for attached Android device ({serial})"
                    );
                }
            }
            Err(err) => {
                let err_key = format!("reverse:{err}");
                if state.last_reverse_errors.get(&serial).map(String::as_str)
                    != Some(err_key.as_str())
                {
                    warn!(
                        "Failed to activate USB-C ADB reverse bridge ({port_spec}) for {serial}: {err}"
                    );
                    state.last_reverse_errors.insert(serial.clone(), err_key);
                }
            }
        }
    }
}

fn poll_loop(running: &AtomicBool, mut adb_path: PathBuf, bridge_port: u16) {
    let mut state = PollState::default();

    while running.load(Ordering::Relaxed) {
        if !adb_path.is_file()
            && let Some(refreshed) = find_adb_executable()
        {
            adb_path = refreshed;
        }

        poll_once_with(
            &mut state,
            bridge_port,
            || running.load(Ordering::Relaxed),
            |args| run_adb_hidden(&adb_path, args),
        );

        for _ in 0..30 {
            if !running.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(POLL_INTERVAL / 30);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_physical_usb_serials_and_ignores_wireless_or_offline() {
        let sample = "\
List of devices attached
* daemon started successfully
ABC1234567\tdevice
192.168.1.87:5555\tdevice
adb-xyz._adb-tls-connect._tcp\tdevice
OFFLINE99\toffline
UNAUTH01\tunauthorized
DEF7654321\tdevice
";
        assert_eq!(
            parse_usb_device_serials(sample),
            vec!["ABC1234567".to_string(), "DEF7654321".to_string()]
        );
    }

    #[test]
    fn parses_usb_device_inventory_by_state_and_filters_wireless() {
        let sample = "\
* daemon not running; starting now at tcp:5037
* daemon started successfully
List of devices attached
ABC1234567\tdevice
192.168.1.87:5555\tdevice
192.168.1.88:5555\tunauthorized
192.168.1.89:5555\toffline
adb-xyz._adb-tls-connect._tcp\tdevice
adb-unauth._adb-tls-connect._tcp\tunauthorized
adb-offline._adb-tls-connect._tcp\toffline
OFFLINE99\toffline
UNAUTH01\tunauthorized
UNAUTH01\tunauthorized
DEF7654321\tdevice
ABC1234567\tdevice
";
        let inv = parse_usb_device_inventory(sample);
        assert_eq!(
            inv,
            AdbDeviceInventory {
                ready_usb_serials: vec!["ABC1234567".to_string(), "DEF7654321".to_string()],
                unauthorized_usb_serials: vec!["UNAUTH01".to_string()],
                offline_usb_serials: vec!["OFFLINE99".to_string()],
            }
        );
    }

    #[test]
    fn reverse_list_parser_matches_exact_port_pair_only() {
        assert!(reverse_list_has_port("UsbFfs tcp:47891 tcp:47891\n", 47891));
        assert!(reverse_list_has_port(
            "host-123 tcp:47891 tcp:47891\r\n",
            47891
        ));
        assert!(reverse_list_has_port("tcp:47891 tcp:47891", 47891));
        assert!(reverse_list_has_port(
            "(reverse) tcp:8080 tcp:8080\nUsbFfs tcp:47891 tcp:47891\n",
            47891
        ));

        assert!(!reverse_list_has_port("", 47891));
        assert!(!reverse_list_has_port(
            "UsbFfs tcp:478910 tcp:478910\n",
            47891
        ));
        assert!(!reverse_list_has_port(
            "UsbFfs tcp:47891 tcp:47892\n",
            47891
        ));
        assert!(!reverse_list_has_port(
            "UsbFfs tcp:47890 tcp:47891\n",
            47891
        ));
        assert!(!reverse_list_has_port(
            "UsbFfs localabstract:vela tcp:47891\n",
            47891
        ));
    }

    #[test]
    fn watcher_process_guard_blocks_localsystem_and_allows_interactive_user() {
        assert!(!should_start_watcher_in_process(true));
        assert!(should_start_watcher_in_process(false));
    }

    #[test]
    fn builds_standard_windows_adb_candidate_paths() {
        let paths = standard_adb_candidates(
            Some(r"C:\Users\user\AppData\Local"),
            Some(r"C:\Users\user"),
            Some(r"C:\Program Files"),
        );
        assert!(
            paths
                .iter()
                .any(|p| p.to_string_lossy().ends_with("adb.exe"))
        );
        assert!(paths.iter().any(|p| {
            let s = p.to_string_lossy();
            s.contains("platform-tools") && s.contains(r"C:\Users\user") && !s.contains("AppData")
        }));
        assert!(paths.len() >= 5);
    }

    #[test]
    fn poll_once_self_heals_dropped_reverse_rule_for_already_active_serial() {
        let mut state = PollState::default();
        let devices_out = "List of devices attached\nR52W700AAAA\tdevice\nUNAUTH01\tunauthorized\n";

        // Tick 1: newly attached device with empty reverse list -> activates rule.
        let mut calls_tick1: Vec<Vec<String>> = Vec::new();
        poll_once_with(
            &mut state,
            47891,
            || true,
            |args| {
                calls_tick1.push(args.iter().map(|s| (*s).to_string()).collect());
                match args {
                    ["devices"] => Ok(devices_out.to_string()),
                    ["-s", "R52W700AAAA", "reverse", "--list"] => Ok(String::new()),
                    ["-s", "R52W700AAAA", "reverse", "tcp:47891", "tcp:47891"] => Ok(String::new()),
                    _ => panic!("unexpected adb args: {args:?}"),
                }
            },
        );
        assert!(state.active_serials.contains("R52W700AAAA"));
        assert_eq!(state.last_unauthorized, vec!["UNAUTH01".to_string()]);
        assert_eq!(calls_tick1.len(), 3);

        // Tick 2: rule is present in `reverse --list` -> does NOT re-run `adb reverse`.
        let mut calls_tick2: Vec<Vec<String>> = Vec::new();
        poll_once_with(
            &mut state,
            47891,
            || true,
            |args| {
                calls_tick2.push(args.iter().map(|s| (*s).to_string()).collect());
                match args {
                    ["devices"] => Ok(devices_out.to_string()),
                    ["-s", "R52W700AAAA", "reverse", "--list"] => {
                        Ok("UsbFfs tcp:47891 tcp:47891\n".to_string())
                    }
                    _ => panic!("unexpected adb args: {args:?}"),
                }
            },
        );
        assert_eq!(calls_tick2.len(), 2);

        // Tick 3: adbd silently drops the reverse rule while serial stays in `adb devices` ->
        // MUST self-heal by re-running `adb reverse tcp:47891 tcp:47891`.
        let mut calls_tick3: Vec<Vec<String>> = Vec::new();
        poll_once_with(
            &mut state,
            47891,
            || true,
            |args| {
                calls_tick3.push(args.iter().map(|s| (*s).to_string()).collect());
                match args {
                    ["devices"] => Ok(devices_out.to_string()),
                    ["-s", "R52W700AAAA", "reverse", "--list"] => Ok(String::new()),
                    ["-s", "R52W700AAAA", "reverse", "tcp:47891", "tcp:47891"] => Ok(String::new()),
                    _ => panic!("unexpected adb args: {args:?}"),
                }
            },
        );
        assert_eq!(calls_tick3.len(), 3);
        assert_eq!(
            calls_tick3[2],
            vec!["-s", "R52W700AAAA", "reverse", "tcp:47891", "tcp:47891"]
        );
    }

    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    fn write_fake_adb_script(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let script_path = dir.join("fake-adb.sh");
        let escaped_dir = dir.to_string_lossy().replace('\'', "'\\''");
        let script = format!(
            r#"#!/bin/sh
STATE_DIR='{escaped_dir}'
MODE_FILE="$STATE_DIR/mode.txt"
REV_FILE="$STATE_DIR/reverse.txt"
LOG_FILE="$STATE_DIR/calls.log"
printf '%s\n' "$*" >> "$LOG_FILE"
MODE=""
if [ -f "$MODE_FILE" ]; then
    MODE=$(cat "$MODE_FILE")
fi
if [ "$1" = "devices" ]; then
    if [ "$MODE" = "devices_error" ]; then
        printf 'adb: error: daemon not running on tcp:5037\n' >&2
        exit 1
    fi
    printf 'List of devices attached\n'
    printf '192.168.1.99:5555\tdevice\n'
    case "$MODE" in
        unauthorized)
            printf 'FAKEUSB001\tunauthorized\n'
            ;;
        device|reverse_list_error)
            printf 'FAKEUSB001\tdevice\n'
            ;;
        offline)
            printf 'FAKEUSB001\toffline\n'
            ;;
    esac
    exit 0
fi
if [ "$1" = "-s" ] && [ "$3" = "reverse" ] && [ "$4" = "--list" ]; then
    if [ "$MODE" = "reverse_list_error" ]; then
        printf "adb: error: device '%s' not found\n" "$2" >&2
        exit 1
    fi
    if [ -f "$REV_FILE" ]; then
        cat "$REV_FILE"
    fi
    exit 0
fi
if [ "$1" = "-s" ] && [ "$3" = "reverse" ]; then
    printf 'UsbFfs %s %s\n' "$4" "$5" > "$REV_FILE"
    exit 0
fi
printf 'adb: unsupported args: %s\n' "$*" >&2
exit 1
"#
        );
        std::fs::write(&script_path, script).unwrap();
        let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script_path, perms).unwrap();
        script_path
    }

    #[cfg(windows)]
    fn write_fake_adb_script(dir: &Path) -> PathBuf {
        let script_path = dir.join("fake-adb.cmd");
        let dir_str = dir.to_string_lossy();
        let script = format!(
            "@echo off\r\n\
setlocal\r\n\
set \"STATE_DIR={dir_str}\"\r\n\
set \"MODE_FILE=%STATE_DIR%\\mode.txt\"\r\n\
set \"REV_FILE=%STATE_DIR%\\reverse.txt\"\r\n\
set \"LOG_FILE=%STATE_DIR%\\calls.log\"\r\n\
>>\"%LOG_FILE%\" echo %*\r\n\
set \"MODE=\"\r\n\
if exist \"%MODE_FILE%\" set /p MODE=<\"%MODE_FILE%\"\r\n\
if \"%~1\"==\"devices\" goto :cmd_devices\r\n\
if \"%~1\"==\"-s\" if \"%~3\"==\"reverse\" if \"%~4\"==\"--list\" goto :cmd_rev_list\r\n\
if \"%~1\"==\"-s\" if \"%~3\"==\"reverse\" goto :cmd_rev_set\r\n\
>&2 echo adb: unsupported args: %*\r\n\
exit 1\r\n\
:cmd_devices\r\n\
if \"%MODE%\"==\"devices_error\" goto :err_devices\r\n\
echo List of devices attached\r\n\
echo 192.168.1.99:5555 device\r\n\
if \"%MODE%\"==\"unauthorized\" echo FAKEUSB001 unauthorized\r\n\
if \"%MODE%\"==\"device\" echo FAKEUSB001 device\r\n\
if \"%MODE%\"==\"reverse_list_error\" echo FAKEUSB001 device\r\n\
if \"%MODE%\"==\"offline\" echo FAKEUSB001 offline\r\n\
exit 0\r\n\
:err_devices\r\n\
>&2 echo adb: error: daemon not running on tcp:5037\r\n\
exit 1\r\n\
:cmd_rev_list\r\n\
if \"%MODE%\"==\"reverse_list_error\" goto :err_rev_list\r\n\
if exist \"%REV_FILE%\" type \"%REV_FILE%\"\r\n\
exit 0\r\n\
:err_rev_list\r\n\
>&2 echo adb: error: device '%~2' not found\r\n\
exit 1\r\n\
:cmd_rev_set\r\n\
>\"%REV_FILE%\" echo UsbFfs %~4 %~5\r\n\
exit 0\r\n"
        );
        std::fs::write(&script_path, script).unwrap();
        script_path
    }

    #[test]
    fn fake_adb_subprocess_integration_walks_full_state_lifecycle_and_self_heals() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "vela-win-fake-adb-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TempDirGuard(dir.clone());

        let fake_adb = write_fake_adb_script(&dir);
        let mode_file = dir.join("mode.txt");
        let rev_file = dir.join("reverse.txt");
        let log_file = dir.join("calls.log");

        let read_calls = || -> Vec<String> {
            std::fs::read_to_string(&log_file)
                .unwrap_or_default()
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        };
        let clear_calls = || {
            let _ = std::fs::remove_file(&log_file);
        };
        let set_mode = |mode: &str| {
            #[cfg(windows)]
            let content = format!("{mode}\r\n");
            #[cfg(not(windows))]
            let content = format!("{mode}\n");
            std::fs::write(&mode_file, content).unwrap();
        };

        let mut state = PollState::default();
        let port = DEFAULT_USB_BRIDGE_PORT;

        // (a) unauthorized device -> recorded in last_unauthorized, no `reverse` called.
        set_mode("unauthorized");
        clear_calls();
        poll_once_with(
            &mut state,
            port,
            || true,
            |args| run_adb_hidden(&fake_adb, args),
        );
        assert_eq!(state.last_unauthorized, vec!["FAKEUSB001".to_string()]);
        assert!(state.active_serials.is_empty());
        assert!(state.last_devices_err.is_none());
        assert_eq!(read_calls(), vec!["devices".to_string()]);
        assert!(!rev_file.exists());

        // (b) device becomes ready (`device`) with empty `reverse --list` -> calls `reverse` and updates fake state.
        set_mode("device");
        clear_calls();
        poll_once_with(
            &mut state,
            port,
            || true,
            |args| run_adb_hidden(&fake_adb, args),
        );
        assert!(state.last_unauthorized.is_empty());
        assert!(state.active_serials.contains("FAKEUSB001"));
        assert_eq!(
            read_calls(),
            vec![
                "devices".to_string(),
                "-s FAKEUSB001 reverse --list".to_string(),
                format!("-s FAKEUSB001 reverse tcp:{port} tcp:{port}"),
            ]
        );
        let rev_content = std::fs::read_to_string(&rev_file).unwrap();
        assert!(
            reverse_list_has_port(&rev_content, port),
            "expected fake reverse state to record tcp:{port}, got: {rev_content:?}"
        );

        // (c) next poll sees rule in `reverse --list` -> idempotent no-op (does NOT re-run `reverse`).
        clear_calls();
        poll_once_with(
            &mut state,
            port,
            || true,
            |args| run_adb_hidden(&fake_adb, args),
        );
        assert!(state.active_serials.contains("FAKEUSB001"));
        assert_eq!(
            read_calls(),
            vec![
                "devices".to_string(),
                "-s FAKEUSB001 reverse --list".to_string(),
            ]
        );

        // (d) external fault clears fake reverse state (`adbd` restart) -> next poll auto-heals by re-running `reverse`.
        std::fs::remove_file(&rev_file).unwrap();
        clear_calls();
        poll_once_with(
            &mut state,
            port,
            || true,
            |args| run_adb_hidden(&fake_adb, args),
        );
        assert!(state.active_serials.contains("FAKEUSB001"));
        assert_eq!(
            read_calls(),
            vec![
                "devices".to_string(),
                "-s FAKEUSB001 reverse --list".to_string(),
                format!("-s FAKEUSB001 reverse tcp:{port} tcp:{port}"),
            ]
        );
        assert!(reverse_list_has_port(
            &std::fs::read_to_string(&rev_file).unwrap(),
            port
        ));

        // (e1) device transitions to `offline` -> tracked in `last_offline`, cleared from `active_serials`, no `reverse`.
        set_mode("offline");
        clear_calls();
        poll_once_with(
            &mut state,
            port,
            || true,
            |args| run_adb_hidden(&fake_adb, args),
        );
        assert_eq!(state.last_offline, vec!["FAKEUSB001".to_string()]);
        assert!(state.active_serials.is_empty());
        assert_eq!(read_calls(), vec!["devices".to_string()]);

        // (e2) `reverse --list` exits non-zero with stderr -> clean error recorded in `last_reverse_errors` without panicking.
        set_mode("reverse_list_error");
        clear_calls();
        poll_once_with(
            &mut state,
            port,
            || true,
            |args| run_adb_hidden(&fake_adb, args),
        );
        let rev_err = state
            .last_reverse_errors
            .get("FAKEUSB001")
            .expect("expected reverse --list error to be captured");
        assert!(
            rev_err.contains("device 'FAKEUSB001' not found"),
            "unexpected reverse error detail: {rev_err}"
        );
        assert_eq!(
            read_calls(),
            vec![
                "devices".to_string(),
                "-s FAKEUSB001 reverse --list".to_string(),
            ]
        );

        // (e3) `adb devices` exits non-zero with stderr -> clean error recorded in `last_devices_err` without panicking.
        set_mode("devices_error");
        clear_calls();
        poll_once_with(
            &mut state,
            port,
            || true,
            |args| run_adb_hidden(&fake_adb, args),
        );
        let dev_err = state
            .last_devices_err
            .as_deref()
            .expect("expected devices error to be captured");
        assert!(
            dev_err.contains("daemon not running on tcp:5037"),
            "unexpected devices error detail: {dev_err}"
        );
        assert_eq!(read_calls(), vec!["devices".to_string()]);

        // Direct `run_adb_hidden` error check confirms stderr propagation.
        let direct_err = run_adb_hidden(&fake_adb, &["devices"]).unwrap_err();
        assert!(direct_err.contains("daemon not running on tcp:5037"));
    }
}
