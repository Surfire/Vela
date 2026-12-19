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

use crate::health::{UsbWatcherEvidence, redact_device_serial};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tracing::{info, warn};

pub const DEFAULT_USB_BRIDGE_PORT: u16 = vela_transport::DEFAULT_USB_BRIDGE_PORT;
const POLL_INTERVAL: Duration = Duration::from_secs(3);
const MISSING_TOOL_REDISCOVER_INTERVAL: Duration = Duration::from_secs(30);
const DEFAULT_ADB_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_ADB_OUTPUT_BYTES: usize = 256 * 1024;
pub const DEVICE_CHANGE_DEBOUNCE_MS: u64 = 250;

/// Structured error returned by bounded, cancellable ADB subprocess execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdbCommandError {
    SpawnFailed(String),
    TimedOut { timeout_ms: u64 },
    Cancelled,
    ExitFailed(String),
}

impl std::fmt::Display for AdbCommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SpawnFailed(msg) => write!(f, "{msg}"),
            Self::TimedOut { timeout_ms } => write!(f, "adb timed out after {timeout_ms}ms"),
            Self::Cancelled => write!(f, "adb command cancelled"),
            Self::ExitFailed(msg) => write!(f, "{msg}"),
        }
    }
}

/// Coalesces bursts of Win32 `WM_DEVICECHANGE` notifications into a single delayed re-scan.
#[derive(Debug, Clone)]
pub struct DeviceChangeDebouncer {
    window: Duration,
    pending_since: Option<Instant>,
}

impl Default for DeviceChangeDebouncer {
    fn default() -> Self {
        Self::new(Duration::from_millis(DEVICE_CHANGE_DEBOUNCE_MS))
    }
}

impl DeviceChangeDebouncer {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            pending_since: None,
        }
    }

    pub fn notify(&mut self, now: Instant) -> Duration {
        self.pending_since = Some(now);
        self.window
    }

    pub fn poll_ready(&mut self, now: Instant) -> bool {
        let Some(since) = self.pending_since else {
            return false;
        };
        if now.saturating_duration_since(since) >= self.window {
            self.pending_since = None;
            true
        } else {
            false
        }
    }

    pub fn is_pending(&self) -> bool {
        self.pending_since.is_some()
    }
}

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
    wake: Arc<(Mutex<u64>, Condvar)>,
}

impl UsbAdbBridgeWatcher {
    /// Starts the watcher in interactive user processes.
    /// Strictly skips searching or executing `adb.exe` when running as `LocalSystem`.
    pub fn start(bridge_port: u16) -> Self {
        Self::start_with_observer(bridge_port, 0, |_| {})
    }

    /// Starts the watcher and emits privacy-safe [`UsbWatcherEvidence`] snapshots whenever
    /// tool availability, device state, or verified `reverse --list` mapping changes.
    pub fn start_with_observer<F>(bridge_port: u16, quic_udp_port: u16, on_update: F) -> Self
    where
        F: Fn(UsbWatcherEvidence) + Send + 'static,
    {
        let running = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((Mutex::new(0u64), Condvar::new()));
        if !should_start_watcher_in_process(crate::service::is_running_as_system()) {
            info!(
                "Skipping USB-C ADB bridge watcher in LocalSystem session-agent; interactive user desktop companion owns adb reverse to avoid systemprofile adbkey and adb server conflicts"
            );
            on_update(UsbWatcherEvidence {
                tool_available: false,
                skipped_as_system: true,
                quic_udp_port,
                bridge_tcp_port: bridge_port,
                checked_generation: 1,
                ..Default::default()
            });
            return Self { running, wake };
        }

        running.store(true, Ordering::SeqCst);
        let flag = Arc::clone(&running);
        let wake_bg = Arc::clone(&wake);
        let _ = std::thread::Builder::new()
            .name("vela-win-usb-adb".to_string())
            .spawn(move || {
                poll_loop(
                    &flag,
                    &wake_bg,
                    bridge_port,
                    quic_udp_port,
                    find_adb_executable(),
                    on_update,
                );
                flag.store(false, Ordering::SeqCst);
            });
        Self { running, wake }
    }

    /// Requests an immediate coalesced re-scan (e.g. manual UI re-check or debounced `WM_DEVICECHANGE`).
    pub fn trigger_recheck(&self) {
        if let Ok(mut seq) = self.wake.0.lock() {
            *seq = seq.wrapping_add(1);
            self.wake.1.notify_all();
        }
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        if let Ok(mut seq) = self.wake.0.lock() {
            *seq = seq.wrapping_add(1);
            self.wake.1.notify_all();
        }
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
    had_ready_device: bool,
    last_unauthorized: Vec<String>,
    last_offline: Vec<String>,
    last_devices_err: Option<String>,
    last_reverse_errors: HashMap<String, String>,
    last_evidence: Option<UsbWatcherEvidence>,
    generation: u64,
}

fn read_bounded_pipe<R: Read>(mut reader: R, limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(n) = reader.read(&mut buf) {
        if n == 0 {
            break;
        }
        let remaining = limit.saturating_sub(out.len());
        if remaining > 0 {
            out.extend_from_slice(&buf[..n.min(remaining)]);
        }
    }
    out
}

/// Runs `adb` hidden (`CREATE_NO_WINDOW`) with a bounded timeout, cooperative cancellation,
/// and concurrent stdout/stderr draining so large output or hung `adb.exe` never deadlocks.
pub fn run_adb_hidden_bounded(
    adb_path: &Path,
    args: &[&str],
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<String, AdbCommandError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(AdbCommandError::Cancelled);
    }
    let mut cmd = std::process::Command::new(adb_path);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .spawn()
        .map_err(|err| AdbCommandError::SpawnFailed(format!("failed to spawn adb: {err}")))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let (stdout_tx, stdout_rx) = std::sync::mpsc::channel();
    let (stderr_tx, stderr_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let bytes = stdout_pipe
            .map(|p| read_bounded_pipe(p, MAX_ADB_OUTPUT_BYTES))
            .unwrap_or_default();
        let _ = stdout_tx.send(bytes);
    });
    std::thread::spawn(move || {
        let bytes = stderr_pipe
            .map(|p| read_bounded_pipe(p, MAX_ADB_OUTPUT_BYTES))
            .unwrap_or_default();
        let _ = stderr_tx.send(bytes);
    });

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => {
                if cancel.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(AdbCommandError::Cancelled);
                }
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(AdbCommandError::TimedOut {
                        timeout_ms: timeout.as_millis() as u64,
                    });
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(AdbCommandError::SpawnFailed(format!(
                    "failed waiting on adb: {err}"
                )));
            }
        }
    };

    // Bound pipe drain waits so an inherited grandchild FD (e.g. adb daemon) never stalls cancel/timeout.
    let drain_wait = if status.is_ok() {
        Duration::from_millis(500)
    } else {
        Duration::from_millis(100)
    };
    let stdout_bytes = stdout_rx.recv_timeout(drain_wait).unwrap_or_default();
    let stderr_bytes = stderr_rx.recv_timeout(drain_wait).unwrap_or_default();
    let status = status?;
    let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
    if !status.success() {
        let detail = if !stderr.is_empty() {
            stderr
        } else {
            let trimmed_out = stdout.trim();
            if !trimmed_out.is_empty() {
                trimmed_out.to_string()
            } else {
                format!("exit status {status}")
            }
        };
        return Err(AdbCommandError::ExitFailed(detail));
    }
    Ok(stdout)
}

#[cfg(test)]
fn run_adb_hidden(adb_path: &Path, args: &[&str]) -> Result<String, String> {
    let cancel = AtomicBool::new(false);
    run_adb_hidden_bounded(adb_path, args, DEFAULT_ADB_TIMEOUT, &cancel)
        .map_err(|err| err.to_string())
}

fn poll_once_with<F>(
    state: &mut PollState,
    bridge_port: u16,
    still_running: impl Fn() -> bool,
    mut run_adb: F,
) -> UsbWatcherEvidence
where
    F: FnMut(&[&str]) -> Result<String, String>,
{
    state.generation = state.generation.wrapping_add(1).max(1);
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
            let recently_disconnected = state.had_ready_device;
            state.active_serials.clear();
            state.had_ready_device = false;
            return UsbWatcherEvidence {
                tool_available: true,
                bridge_tcp_port: bridge_port,
                last_error_code: Some("devices_failed".to_string()),
                recently_disconnected,
                checked_generation: state.generation,
                ..Default::default()
            };
        }
    };

    let inventory = parse_usb_device_inventory(&stdout);

    let mut unauthorized = inventory.unauthorized_usb_serials;
    unauthorized.sort();
    if unauthorized != state.last_unauthorized {
        if !unauthorized.is_empty() {
            let redacted: Vec<String> = unauthorized
                .iter()
                .map(|s| redact_device_serial(s))
                .collect();
            warn!(
                "USB Android device detected in 'unauthorized' state ({}); accept the USB debugging prompt on the device",
                redacted.join(", ")
            );
        }
        state.last_unauthorized = unauthorized.clone();
    }

    let mut offline = inventory.offline_usb_serials;
    offline.sort();
    if offline != state.last_offline {
        if !offline.is_empty() {
            let redacted: Vec<String> = offline.iter().map(|s| redact_device_serial(s)).collect();
            warn!(
                "USB Android device detected in 'offline' state ({}); reconnect the USB cable or toggle USB debugging on the device",
                redacted.join(", ")
            );
        }
        state.last_offline = offline.clone();
    }

    let mut ready = inventory.ready_usb_serials;
    ready.sort();
    let ready_count = ready.len();
    let redacted_hint = ready
        .first()
        .or_else(|| unauthorized.first())
        .or_else(|| offline.first())
        .map(|s| redact_device_serial(s));
    let recently_disconnected = state.had_ready_device && ready_count == 0;
    state.had_ready_device = ready_count > 0;

    let ready_set: HashSet<String> = ready.iter().cloned().collect();
    state.active_serials.retain(|s| ready_set.contains(s));
    state
        .last_reverse_errors
        .retain(|s, _| ready_set.contains(s));

    let mut mapping_verified = false;
    let mut mapping_pending = false;
    let mut last_error_code: Option<String> = None;

    for serial in ready {
        if !still_running() {
            break;
        }
        let redacted = redact_device_serial(&serial);

        match run_adb(&["-s", &serial, "reverse", "--list"]) {
            Ok(list_out) if reverse_list_has_port(&list_out, bridge_port) => {
                state.active_serials.insert(serial.clone());
                state.last_reverse_errors.remove(&serial);
                mapping_verified = true;
                continue;
            }
            Ok(_) => {
                mapping_pending = true;
                state.active_serials.remove(&serial);
            }
            Err(err) => {
                mapping_pending = true;
                state.active_serials.remove(&serial);
                last_error_code = Some("reverse_list_failed".to_string());
                let err_key = format!("list:{err}");
                if state.last_reverse_errors.get(&serial).map(String::as_str)
                    != Some(err_key.as_str())
                {
                    warn!(
                        "USB-C ADB reverse probe failed (`reverse --list`) for {redacted}: {err}"
                    );
                    state.last_reverse_errors.insert(serial.clone(), err_key);
                }
                continue;
            }
        }

        let was_active = state.active_serials.contains(&serial);
        match run_adb(&["-s", &serial, "reverse", &port_spec, &port_spec]) {
            Ok(_) => {
                // Anti-regression law: NEVER trust `reverse` exit code alone — immediately re-run
                // `reverse --list` and verify exact `tcp:<bridge_port> tcp:<bridge_port>`.
                match run_adb(&["-s", &serial, "reverse", "--list"]) {
                    Ok(verify_out) if reverse_list_has_port(&verify_out, bridge_port) => {
                        state.active_serials.insert(serial.clone());
                        state.last_reverse_errors.remove(&serial);
                        mapping_verified = true;
                        if was_active {
                            info!(
                                "Re-verified dropped USB-C ADB reverse bridge ({port_spec}) for attached Android device ({redacted})"
                            );
                        } else {
                            info!(
                                "Verified USB-C ADB reverse bridge ({port_spec}) for attached Android device ({redacted})"
                            );
                        }
                    }
                    Ok(_) => {
                        state.active_serials.remove(&serial);
                        mapping_pending = true;
                        last_error_code = Some("reverse_verify_failed".to_string());
                        warn!(
                            "USB-C ADB reverse exited 0 for {redacted}, but `reverse --list` did not confirm {port_spec}"
                        );
                    }
                    Err(err) => {
                        state.active_serials.remove(&serial);
                        mapping_pending = true;
                        last_error_code = Some("reverse_verify_failed".to_string());
                        let err_key = format!("verify:{err}");
                        if state.last_reverse_errors.get(&serial).map(String::as_str)
                            != Some(err_key.as_str())
                        {
                            warn!(
                                "Failed to verify USB-C ADB reverse bridge ({port_spec}) for {redacted}: {err}"
                            );
                            state.last_reverse_errors.insert(serial.clone(), err_key);
                        }
                    }
                }
            }
            Err(err) => {
                state.active_serials.remove(&serial);
                mapping_pending = true;
                last_error_code = Some("reverse_failed".to_string());
                let err_key = format!("reverse:{err}");
                if state.last_reverse_errors.get(&serial).map(String::as_str)
                    != Some(err_key.as_str())
                {
                    warn!(
                        "Failed to activate USB-C ADB reverse bridge ({port_spec}) for {redacted}: {err}"
                    );
                    state.last_reverse_errors.insert(serial.clone(), err_key);
                }
            }
        }
    }

    UsbWatcherEvidence {
        tool_available: true,
        skipped_as_system: false,
        ready_device_count: ready_count,
        unauthorized_device_count: unauthorized.len(),
        offline_device_count: offline.len(),
        mapping_verified,
        mapping_pending,
        bridge_listener_ready: false,
        quic_udp_port: 0,
        bridge_tcp_port: bridge_port,
        redacted_device_hint: redacted_hint,
        last_error_code,
        recently_disconnected,
        checked_generation: state.generation,
    }
}

fn wait_interruptible(wake: &(Mutex<u64>, Condvar), running: &AtomicBool, duration: Duration) {
    let Ok(mut seq_guard) = wake.0.lock() else {
        std::thread::sleep(duration.min(Duration::from_millis(250)));
        return;
    };
    let start_seq = *seq_guard;
    let deadline = Instant::now() + duration;
    while running.load(Ordering::Relaxed) && *seq_guard == start_seq {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remain = (deadline - now).min(Duration::from_millis(500));
        let Ok((next_guard, _)) = wake.1.wait_timeout(seq_guard, remain) else {
            break;
        };
        seq_guard = next_guard;
    }
}

fn poll_loop<F>(
    running: &AtomicBool,
    wake: &(Mutex<u64>, Condvar),
    bridge_port: u16,
    quic_udp_port: u16,
    mut adb_path: Option<PathBuf>,
    on_update: F,
) where
    F: Fn(UsbWatcherEvidence),
{
    let mut state = PollState::default();

    while running.load(Ordering::Relaxed) {
        if adb_path.as_ref().is_none_or(|p| !p.is_file()) {
            adb_path = find_adb_executable();
        }

        let Some(ref active_adb) = adb_path else {
            state.generation = state.generation.wrapping_add(1).max(1);
            state.active_serials.clear();
            state.had_ready_device = false;
            let ev = UsbWatcherEvidence {
                tool_available: false,
                quic_udp_port,
                bridge_tcp_port: bridge_port,
                checked_generation: state.generation,
                ..Default::default()
            };
            let changed = state.last_evidence.as_ref().is_none_or(|prev| {
                prev.tool_available != ev.tool_available
                    || prev.ready_device_count != ev.ready_device_count
                    || prev.mapping_verified != ev.mapping_verified
                    || prev.last_error_code != ev.last_error_code
            });
            if changed {
                info!(
                    "USB-C ADB bridge inactive: adb.exe not found; low-frequency rediscovery armed"
                );
                state.last_evidence = Some(ev.clone());
                on_update(ev);
            }
            wait_interruptible(wake, running, MISSING_TOOL_REDISCOVER_INTERVAL);
            continue;
        };

        let mut ev = poll_once_with(
            &mut state,
            bridge_port,
            || running.load(Ordering::Relaxed),
            |args| {
                run_adb_hidden_bounded(active_adb, args, DEFAULT_ADB_TIMEOUT, running)
                    .map_err(|e| e.to_string())
            },
        );
        ev.quic_udp_port = quic_udp_port;
        let changed = state.last_evidence.as_ref().is_none_or(|prev| {
            let mut a = prev.clone();
            let mut b = ev.clone();
            a.checked_generation = 0;
            b.checked_generation = 0;
            a != b
        });
        if changed {
            state.last_evidence = Some(ev.clone());
            on_update(ev);
        }

        wait_interruptible(wake, running, POLL_INTERVAL);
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

        // Tick 1: newly attached device with empty reverse list -> activates rule and re-verifies via `reverse --list`.
        let mut calls_tick1: Vec<Vec<String>> = Vec::new();
        let mut rule_installed = false;
        poll_once_with(
            &mut state,
            47891,
            || true,
            |args| {
                calls_tick1.push(args.iter().map(|s| (*s).to_string()).collect());
                match args {
                    ["devices"] => Ok(devices_out.to_string()),
                    ["-s", "R52W700AAAA", "reverse", "--list"] => {
                        if rule_installed {
                            Ok("UsbFfs tcp:47891 tcp:47891\n".to_string())
                        } else {
                            Ok(String::new())
                        }
                    }
                    ["-s", "R52W700AAAA", "reverse", "tcp:47891", "tcp:47891"] => {
                        rule_installed = true;
                        Ok(String::new())
                    }
                    _ => panic!("unexpected adb args: {args:?}"),
                }
            },
        );
        assert!(state.active_serials.contains("R52W700AAAA"));
        assert_eq!(state.last_unauthorized, vec!["UNAUTH01".to_string()]);
        assert_eq!(calls_tick1.len(), 4);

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
        // MUST self-heal by re-running `adb reverse tcp:47891 tcp:47891` and re-verifying.
        let mut calls_tick3: Vec<Vec<String>> = Vec::new();
        let mut rule_reinstalled = false;
        poll_once_with(
            &mut state,
            47891,
            || true,
            |args| {
                calls_tick3.push(args.iter().map(|s| (*s).to_string()).collect());
                match args {
                    ["devices"] => Ok(devices_out.to_string()),
                    ["-s", "R52W700AAAA", "reverse", "--list"] => {
                        if rule_reinstalled {
                            Ok("UsbFfs tcp:47891 tcp:47891\n".to_string())
                        } else {
                            Ok(String::new())
                        }
                    }
                    ["-s", "R52W700AAAA", "reverse", "tcp:47891", "tcp:47891"] => {
                        rule_reinstalled = true;
                        Ok(String::new())
                    }
                    _ => panic!("unexpected adb args: {args:?}"),
                }
            },
        );
        assert_eq!(calls_tick3.len(), 4);
        assert_eq!(
            calls_tick3[2],
            vec!["-s", "R52W700AAAA", "reverse", "tcp:47891", "tcp:47891"]
        );
        assert_eq!(
            calls_tick3[3],
            vec!["-s", "R52W700AAAA", "reverse", "--list"]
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
                "-s FAKEUSB001 reverse --list".to_string(),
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
                "-s FAKEUSB001 reverse --list".to_string(),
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

    #[test]
    fn reverse_fake_success_does_not_mark_verified_and_distinguishes_ports() {
        let mut state = PollState::default();
        // QUIC UDP port (47890) rule MUST NOT satisfy TCP bridge port (47891).
        assert!(!reverse_list_has_port(
            "UsbFfs tcp:47890 tcp:47890\n",
            47891
        ));
        assert!(!reverse_list_has_port(
            "UsbFfs tcp:47891 tcp:47890\n",
            47891
        ));
        assert!(reverse_list_has_port("UsbFfs tcp:47891 tcp:47891\n", 47891));

        let mut list_calls = 0usize;
        let ev = poll_once_with(
            &mut state,
            47891,
            || true,
            |args| match args {
                ["devices"] => Ok("List of devices attached\nSERIAL123456\tdevice\n".into()),
                ["-s", "SERIAL123456", "reverse", "--list"] => {
                    list_calls += 1;
                    // Both pre-check and post-reverse verification return empty (fake exit-0 success!).
                    Ok(String::new())
                }
                ["-s", "SERIAL123456", "reverse", "tcp:47891", "tcp:47891"] => Ok(String::new()),
                other => Err(format!("unexpected adb args: {other:?}")),
            },
        );
        assert_eq!(list_calls, 2);
        assert!(!ev.mapping_verified);
        assert!(ev.mapping_pending);
        assert_eq!(ev.last_error_code.as_deref(), Some("reverse_verify_failed"));
        assert_eq!(ev.redacted_device_hint.as_deref(), Some("…3456"));
        assert!(state.active_serials.is_empty());

        // Unplug on next poll immediately revokes ready state and sets recently_disconnected.
        let ev_unplug = poll_once_with(
            &mut state,
            47891,
            || true,
            |args| match args {
                ["devices"] => Ok("List of devices attached\n".into()),
                other => Err(format!("unexpected adb args: {other:?}")),
            },
        );
        assert_eq!(ev_unplug.ready_device_count, 0);
        assert!(!ev_unplug.mapping_verified);
        assert!(ev_unplug.recently_disconnected);
    }

    #[test]
    fn device_change_debouncer_coalesces_burst_events() {
        let mut d = DeviceChangeDebouncer::new(Duration::from_millis(250));
        let t0 = Instant::now();
        assert!(!d.poll_ready(t0));
        d.notify(t0);
        assert!(d.is_pending());
        assert!(!d.poll_ready(t0 + Duration::from_millis(200)));
        // Burst event resets window.
        d.notify(t0 + Duration::from_millis(200));
        assert!(!d.poll_ready(t0 + Duration::from_millis(400)));
        assert!(d.poll_ready(t0 + Duration::from_millis(460)));
        assert!(!d.is_pending());
    }

    #[cfg(unix)]
    #[test]
    fn run_adb_hidden_bounded_enforces_timeout_and_cancellation() {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("vela-adb-timeout-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake-slow-adb");
        std::fs::write(&script, "#!/bin/sh\nexec sleep 10\n").unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let err =
            run_adb_hidden_bounded(&script, &["devices"], Duration::from_millis(120), &cancel)
                .unwrap_err();
        assert!(
            matches!(err, AdbCommandError::TimedOut { .. }),
            "got {err:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(3));

        let cancel2 = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel2);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            cancel_bg.store(true, Ordering::Relaxed);
        });
        let started2 = Instant::now();
        let err2 = run_adb_hidden_bounded(&script, &["devices"], Duration::from_secs(10), &cancel2)
            .unwrap_err();
        assert_eq!(err2, AdbCommandError::Cancelled);
        assert!(started2.elapsed() < Duration::from_secs(3));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
