//! Zero-overhead plug-and-play Windows USB-C ADB reverse bridge watcher.
//!
//! Locates `adb.exe` on startup; if not installed, exits immediately with zero background threads
//! and zero CPU usage. When present, polls every 3 seconds with `CREATE_NO_WINDOW` so no console
//! flashes, activating `adb -s <serial> reverse tcp:47891 tcp:47891` for newly attached physical
//! USB Android devices while ignoring wireless TCP/mDNS serials.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tracing::info;

pub const DEFAULT_USB_BRIDGE_PORT: u16 = vela_transport::DEFAULT_USB_BRIDGE_PORT;
const POLL_INTERVAL: Duration = Duration::from_secs(3);

/// Parses `adb devices` stdout into connected physical USB serials, skipping offline/unauthorized
/// devices and wireless `ip:port` or mDNS TLS serials.
pub fn parse_usb_device_serials(output: &str) -> Vec<String> {
    let mut serials = Vec::new();
    let mut seen = HashSet::new();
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
        if state != "device" {
            continue;
        }
        if serial.contains(':') || serial.contains("._adb-tls-connect._tcp") {
            continue;
        }
        if seen.insert(serial.to_string()) {
            serials.push(serial.to_string());
        }
    }
    serials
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
    /// Starts the watcher if `adb` is installed; returns a quiet stopped handle otherwise.
    pub fn start(bridge_port: u16) -> Self {
        let running = Arc::new(AtomicBool::new(false));
        let Some(adb_path) = find_adb_executable() else {
            return Self { running };
        };

        running.store(true, Ordering::SeqCst);
        let flag = Arc::clone(&running);
        let _ = std::thread::Builder::new()
            .name("vela-win-usb-adb".to_string())
            .spawn(move || {
                poll_loop(&flag, &adb_path, bridge_port);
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

fn run_adb_hidden(adb_path: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = std::process::Command::new(adb_path);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn poll_loop(running: &AtomicBool, adb_path: &Path, bridge_port: u16) {
    let mut active_serials: HashSet<String> = HashSet::new();
    let port_spec = format!("tcp:{bridge_port}");

    while running.load(Ordering::Relaxed) {
        if let Some(stdout) = run_adb_hidden(adb_path, &["devices"]) {
            let current: HashSet<String> = parse_usb_device_serials(&stdout).into_iter().collect();
            active_serials.retain(|s| current.contains(s));
            let mut newly_attached: Vec<String> =
                current.difference(&active_serials).cloned().collect();
            newly_attached.sort();
            for serial in newly_attached {
                if !running.load(Ordering::Relaxed) {
                    return;
                }
                if run_adb_hidden(
                    adb_path,
                    &["-s", &serial, "reverse", &port_spec, &port_spec],
                )
                .is_some()
                {
                    active_serials.insert(serial);
                    info!(
                        "Activated USB-C ADB reverse bridge ({port_spec}) for attached Android device"
                    );
                }
            }
        }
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
        assert!(paths.len() >= 3);
    }
}
