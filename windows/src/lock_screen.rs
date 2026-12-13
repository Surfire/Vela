//! Windows lock-screen & secure-desktop detector, SYSTEM thread desktop switcher,
//! and dynamic `sas.dll` (`SendSAS`) remote Ctrl+Alt+Del unlock helper.
//!
//! Pure-Rust classification, SAS chord matching, and state-transition deduplication
//! compile and run unit tests on all platforms; Win32 calls are gated under `#[cfg(windows)]`.

use crate::keymap::mac_modifiers;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Default background poll interval for `LockStateMonitor` (low CPU, zero GPU/hot-path cost).
pub const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(350);

/// macOS ANSI keycode for Forward Delete (`Fn+Delete` / PC `Delete`).
pub const MAC_KEYCODE_FORWARD_DELETE: u16 = 117;

/// macOS ANSI keycode for Backspace (`Delete` on Mac keyboards).
pub const MAC_KEYCODE_BACKSPACE: u16 = 51;

/// Point-in-time snapshot of the active Windows desktop and session lock state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockStateSnapshot {
    /// True when the active Windows session is locked, at the Winlogon desktop, or showing a screen saver.
    pub locked: bool,
    /// True when the active input desktop is the elevated secure desktop (`Winlogon` / UAC).
    pub secure_desktop: bool,
    /// Active Win32 desktop object name (e.g. `"Default"`, `"Winlogon"`, `"Screen-saver"`).
    pub desktop_name: String,
    /// True when the host process holds `LocalSystem` privileges capable of Winlogon capture,
    /// `SetThreadDesktop`, UAC `SendInput`, and `SendSAS(FALSE)`.
    pub service_unlock_available: bool,
    /// Best-effort interactive Windows account name for the active session (may be empty).
    pub suggested_username: String,
}

impl Default for LockStateSnapshot {
    fn default() -> Self {
        Self {
            locked: false,
            secure_desktop: false,
            desktop_name: "Default".to_string(),
            service_unlock_available: false,
            suggested_username: String::new(),
        }
    }
}

/// Classifies a Win32 desktop name returned by `GetUserObjectInformationW(..., UOI_NAME, ...)`
/// into `(locked, secure_desktop)`.
///
/// - `"Winlogon"` -> `(true, true)` (lock screen or UAC secure desktop)
/// - `"Screen-saver"` / `"ScreenSaver"` -> `(true, false)`
/// - `"Default"` (or other normal desktop names) -> `(false, false)`
pub fn classify_desktop_name(desktop_name: &str) -> (bool, bool) {
    let trimmed = desktop_name.trim();
    if trimmed.eq_ignore_ascii_case("winlogon") {
        (true, true)
    } else if trimmed.eq_ignore_ascii_case("screen-saver")
        || trimmed.eq_ignore_ascii_case("screensaver")
    {
        (true, false)
    } else {
        (false, false)
    }
}

/// Combines Win32 desktop-name inspection, `OpenInputDesktop` access-denied hints, and
/// WTS `WTSSessionInfoEx` lock flags into a normalized `LockStateSnapshot`.
pub fn resolve_lock_state(
    desktop_name: Option<&str>,
    open_input_desktop_denied: bool,
    wts_session_locked: Option<bool>,
    service_unlock_available: bool,
    suggested_username: String,
) -> LockStateSnapshot {
    let clean_user = suggested_username.trim().to_string();

    if let Some(raw_name) = desktop_name {
        let trimmed = raw_name.trim();
        let name = if trimmed.is_empty() {
            "Default".to_string()
        } else {
            trimmed.to_string()
        };
        let (desk_locked, secure_desktop) = classify_desktop_name(&name);
        let locked = desk_locked || wts_session_locked.unwrap_or(false);
        return LockStateSnapshot {
            locked,
            secure_desktop,
            desktop_name: name,
            service_unlock_available,
            suggested_username: clean_user,
        };
    }

    if open_input_desktop_denied {
        // Non-SYSTEM processes receive ERROR_ACCESS_DENIED from OpenInputDesktop
        // specifically when Winlogon (lock screen or UAC secure desktop) is active.
        return LockStateSnapshot {
            locked: true,
            secure_desktop: true,
            desktop_name: "Winlogon".to_string(),
            service_unlock_available,
            suggested_username: clean_user,
        };
    }

    let locked = wts_session_locked.unwrap_or(false);
    LockStateSnapshot {
        locked,
        secure_desktop: false,
        desktop_name: if locked {
            "Winlogon".to_string()
        } else {
            "Default".to_string()
        },
        service_unlock_available,
        suggested_username: clean_user,
    }
}

/// Deduplicating state tracker that emits a `LockStateSnapshot` only when state changes.
#[derive(Clone, Debug, Default)]
pub struct LockStateTracker {
    last: Option<LockStateSnapshot>,
}

impl LockStateTracker {
    pub fn new() -> Self {
        Self { last: None }
    }

    /// Records `next` and returns `Some(next)` only when it differs from the previously emitted snapshot.
    pub fn update(&mut self, next: LockStateSnapshot) -> Option<LockStateSnapshot> {
        if self.last.as_ref() == Some(&next) {
            return None;
        }
        self.last = Some(next.clone());
        Some(next)
    }

    /// Returns the most recently observed snapshot, if any.
    pub fn current(&self) -> Option<&LockStateSnapshot> {
        self.last.as_ref()
    }
}

/// Detects whether a Vela `InputEvent::Key` chord represents the Windows Secure Attention Sequence
/// (`Ctrl + Alt + ForwardDelete (117)` OR `Ctrl + Alt + Backspace (51)`).
pub fn is_sas_key_chord(mac_keycode: u16, modifiers: u32) -> bool {
    let has_ctrl = (modifiers & mac_modifiers::CONTROL) != 0;
    let has_alt = (modifiers & mac_modifiers::OPTION) != 0;
    let has_extra = (modifiers & (mac_modifiers::SHIFT | mac_modifiers::COMMAND)) != 0;
    has_ctrl
        && has_alt
        && !has_extra
        && matches!(
            mac_keycode,
            MAC_KEYCODE_FORWARD_DELETE | MAC_KEYCODE_BACKSPACE
        )
}

/// Probes the current Windows lock/secure-desktop state immediately.
pub fn probe_lock_state() -> LockStateSnapshot {
    #[cfg(windows)]
    {
        windows_impl::probe_lock_state_win32()
    }
    #[cfg(not(windows))]
    {
        LockStateSnapshot::default()
    }
}

/// Returns `true` strictly when `desktop_name` identifies the Windows `Winlogon` secure desktop
/// (never `"Default"` or `"Screen-saver"`).
pub fn is_winlogon_desktop_name(desktop_name: &str) -> bool {
    desktop_name.trim().eq_ignore_ascii_case("winlogon")
}

/// Switches the calling thread to the currently active Windows input desktop (`Default`, `Winlogon`,
/// or `Screen-saver`) via `OpenInputDesktop` + `SetThreadDesktop`.
///
/// When running as `LocalSystem`, calling this on capture and input threads allows both GDI
/// lock-screen capture and `SendInput` to operate seamlessly across `WinSta0\Winlogon` and UAC
/// secure desktops. Always closes the opened `HDESK` handle cleanly.
pub fn switch_current_thread_to_input_desktop() -> bool {
    #[cfg(windows)]
    {
        windows_impl::switch_current_thread_to_input_desktop_win32()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Opens the currently active Windows input desktop, verifies its `UOI_NAME` is strictly
/// `"Winlogon"` (refusing `"Default"` or any other desktop!), and attaches the calling thread
/// via `SetThreadDesktop`. Returns `false` if the active desktop is not `"Winlogon"` or if the
/// switch fails — guaranteeing Winlogon unlock typing can NEVER leak onto an unlocked desktop.
pub fn switch_current_thread_to_winlogon_desktop_only() -> bool {
    #[cfg(windows)]
    {
        windows_impl::switch_current_thread_to_winlogon_desktop_only_win32()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Triggers the Windows Secure Attention Sequence (`Ctrl+Alt+Del`) by dynamically loading
/// `sas.dll` strictly from System32 (`LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)`)
/// and invoking `SendSAS(FALSE)`.
///
/// Requires `LocalSystem` privileges and registry policy
/// `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System\SoftwareSASGeneration` (`>= 1`,
/// configured to `3` by `service::install_service`).
pub fn trigger_secure_attention_sequence() -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        windows_impl::trigger_sas_win32()
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("SendSAS is only supported on Windows")
    }
}

/// Lightweight background poller (350ms default interval, zero GPU/hot-path cost) that invokes
/// a callback strictly when `LockStateSnapshot` transitions.
pub struct LockStateMonitor {
    running: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LockStateMonitor {
    /// Starts monitoring the live OS lock/secure-desktop state every `LOCK_POLL_INTERVAL` (350ms).
    pub fn start<F>(on_change: F) -> Self
    where
        F: FnMut(LockStateSnapshot) + Send + 'static,
    {
        Self::start_with_probe(LOCK_POLL_INTERVAL, probe_lock_state, on_change)
    }

    /// Starts monitoring with a custom poll interval and probe function (useful for unit tests).
    pub fn start_with_probe<P, F>(interval: Duration, mut probe: P, mut on_change: F) -> Self
    where
        P: FnMut() -> LockStateSnapshot + Send + 'static,
        F: FnMut(LockStateSnapshot) + Send + 'static,
    {
        let running = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&running);
        let sleep_slice = Duration::from_millis(50).min(interval.max(Duration::from_millis(1)));

        let handle = thread::Builder::new()
            .name("vela-lock-monitor".to_string())
            .spawn(move || {
                let mut tracker = LockStateTracker::new();
                while flag.load(Ordering::Relaxed) {
                    let snapshot = probe();
                    if let Some(changed) = tracker.update(snapshot) {
                        on_change(changed);
                    }
                    let mut waited = Duration::ZERO;
                    while waited < interval && flag.load(Ordering::Relaxed) {
                        let step = (interval - waited).min(sleep_slice);
                        thread::sleep(step);
                        waited += step;
                    }
                }
            })
            .ok();

        Self { running, handle }
    }

    /// Returns `true` while the background monitor thread is active.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    /// Stops the background monitor thread and waits for it to exit cleanly.
    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LockStateMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{LockStateSnapshot, is_winlogon_desktop_name, resolve_lock_state};
    use crate::service;
    use anyhow::{Context, Result};
    use std::ffi::c_void;
    use tracing::{debug, info};
    use windows::Win32::Foundation::{
        ERROR_ACCESS_DENIED, FreeLibrary, GENERIC_ALL, HANDLE, HMODULE,
    };
    use windows::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows::Win32::System::RemoteDesktop::{
        WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK,
        WTS_SESSIONSTATE_UNLOCK, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW,
        WTSSessionInfoEx, WTSUserName,
    };
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, DESKTOP_CREATEMENU,
        DESKTOP_CREATEWINDOW, DESKTOP_ENUMERATE, DESKTOP_HOOKCONTROL, DESKTOP_JOURNALPLAYBACK,
        DESKTOP_JOURNALRECORD, DESKTOP_READOBJECTS, DESKTOP_SWITCHDESKTOP, DESKTOP_WRITEOBJECTS,
        GetUserObjectInformationW, HDESK, OpenInputDesktop, SetThreadDesktop, UOI_NAME,
    };
    use windows::core::{BOOL, HRESULT, PWSTR, s, w};

    struct DesktopGuard(HDESK);

    impl Drop for DesktopGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseDesktop(self.0);
                }
            }
        }
    }

    struct WtsMemoryGuard(*mut c_void);

    impl Drop for WtsMemoryGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    WTSFreeMemory(self.0);
                }
            }
        }
    }

    struct LibraryGuard(HMODULE);

    impl Drop for LibraryGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = FreeLibrary(self.0);
                }
            }
        }
    }

    fn utf16_z_to_string(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    fn query_desktop_handle_name(hdesk: HDESK) -> Option<String> {
        let mut buf = [0u16; 128];
        let mut needed: u32 = 0;
        let ok = unsafe {
            GetUserObjectInformationW(
                HANDLE(hdesk.0),
                UOI_NAME,
                Some(buf.as_mut_ptr() as *mut c_void),
                (buf.len() * std::mem::size_of::<u16>()) as u32,
                Some(&mut needed),
            )
        };
        if ok.is_ok() {
            let name = utf16_z_to_string(&buf);
            if !name.is_empty() {
                return Some(name);
            }
        }
        None
    }

    fn query_input_desktop_name() -> (Option<String>, bool) {
        let open_res =
            unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) };
        let hdesk = match open_res {
            Ok(h) => DesktopGuard(h),
            Err(err) => {
                let denied = err.code() == HRESULT::from_win32(ERROR_ACCESS_DENIED.0);
                return (None, denied);
            }
        };

        (query_desktop_handle_name(hdesk.0), false)
    }

    fn query_wts_session_lock_and_user() -> (Option<bool>, String) {
        let mut wts_locked: Option<bool> = None;
        let mut username = String::new();

        // 1. Query WTSSessionInfoEx for session lock state + fallback username.
        let mut info_buf = PWSTR::null();
        let mut info_bytes: u32 = 0;
        if unsafe {
            WTSQuerySessionInformationW(
                Some(WTS_CURRENT_SERVER_HANDLE),
                WTS_CURRENT_SESSION,
                WTSSessionInfoEx,
                &mut info_buf,
                &mut info_bytes,
            )
        }
        .is_ok()
        {
            let _guard = WtsMemoryGuard(info_buf.0 as *mut c_void);
            if !info_buf.is_null() && (info_bytes as usize) >= std::mem::size_of::<WTSINFOEXW>() {
                let info = unsafe { &*(info_buf.0 as *const WTSINFOEXW) };
                if info.Level == 1 {
                    let level1 = unsafe { &info.Data.WTSInfoExLevel1 };
                    let flags = level1.SessionFlags as u32;
                    wts_locked = match flags {
                        WTS_SESSIONSTATE_LOCK => Some(true),
                        WTS_SESSIONSTATE_UNLOCK => Some(false),
                        _ => None,
                    };
                    username = utf16_z_to_string(&level1.UserName);
                }
            }
        }

        // 2. Prefer WTSUserName (handles usernames longer than WTSINFOEX_LEVEL1_W's 20 chars).
        let mut user_buf = PWSTR::null();
        let mut user_bytes: u32 = 0;
        if unsafe {
            WTSQuerySessionInformationW(
                Some(WTS_CURRENT_SERVER_HANDLE),
                WTS_CURRENT_SESSION,
                WTSUserName,
                &mut user_buf,
                &mut user_bytes,
            )
        }
        .is_ok()
        {
            let _guard = WtsMemoryGuard(user_buf.0 as *mut c_void);
            if !user_buf.is_null() && user_bytes >= 2 {
                let wchar_len = (user_bytes as usize) / std::mem::size_of::<u16>();
                let slice = unsafe { std::slice::from_raw_parts(user_buf.0, wchar_len) };
                let queried = utf16_z_to_string(slice);
                if !queried.trim().is_empty() {
                    username = queried;
                }
            }
        }

        (wts_locked, username)
    }

    pub fn probe_lock_state_win32() -> LockStateSnapshot {
        let (desktop_name, open_denied) = query_input_desktop_name();
        let (wts_locked, suggested_username) = query_wts_session_lock_and_user();
        let service_unlock_available = service::is_running_as_system();
        resolve_lock_state(
            desktop_name.as_deref(),
            open_denied,
            wts_locked,
            service_unlock_available,
            suggested_username,
        )
    }

    fn open_active_input_desktop_for_switch() -> Option<DesktopGuard> {
        const INTERACTIVE_ACCESS: DESKTOP_ACCESS_FLAGS = DESKTOP_ACCESS_FLAGS(
            DESKTOP_READOBJECTS.0
                | DESKTOP_CREATEWINDOW.0
                | DESKTOP_CREATEMENU.0
                | DESKTOP_HOOKCONTROL.0
                | DESKTOP_JOURNALRECORD.0
                | DESKTOP_JOURNALPLAYBACK.0
                | DESKTOP_ENUMERATE.0
                | DESKTOP_WRITEOBJECTS.0
                | DESKTOP_SWITCHDESKTOP.0,
        );
        const FALLBACK_ACCESS: DESKTOP_ACCESS_FLAGS = DESKTOP_ACCESS_FLAGS(
            DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0 | DESKTOP_SWITCHDESKTOP.0,
        );

        let hdesk = unsafe {
            OpenInputDesktop(
                DESKTOP_CONTROL_FLAGS(0),
                false,
                DESKTOP_ACCESS_FLAGS(GENERIC_ALL.0),
            )
            .or_else(|_| OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, INTERACTIVE_ACCESS))
            .or_else(|_| OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, FALLBACK_ACCESS))
        };
        hdesk.ok().map(DesktopGuard)
    }

    pub fn switch_current_thread_to_input_desktop_win32() -> bool {
        let Some(guard) = open_active_input_desktop_for_switch() else {
            return false;
        };
        match unsafe { SetThreadDesktop(guard.0) } {
            Ok(()) => true,
            Err(err) => {
                debug!("SetThreadDesktop failed for active input desktop: {err}");
                false
            }
        }
    }

    pub fn switch_current_thread_to_winlogon_desktop_only_win32() -> bool {
        let Some(guard) = open_active_input_desktop_for_switch() else {
            return false;
        };
        let Some(name) = query_desktop_handle_name(guard.0) else {
            return false;
        };
        if !is_winlogon_desktop_name(&name) {
            debug!(
                "Refusing Winlogon unlock injection because active input desktop is '{name}', not 'Winlogon'"
            );
            return false;
        }
        match unsafe { SetThreadDesktop(guard.0) } {
            Ok(()) => true,
            Err(err) => {
                debug!("SetThreadDesktop(Winlogon) failed: {err}");
                false
            }
        }
    }

    pub fn trigger_sas_win32() -> Result<()> {
        let module = unsafe { LoadLibraryExW(w!("sas.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
            .context("LoadLibraryExW(\"sas.dll\", LOAD_LIBRARY_SEARCH_SYSTEM32) failed")?;
        let _lib_guard = LibraryGuard(module);

        let proc = unsafe { GetProcAddress(module, s!("SendSAS")) }
            .context("GetProcAddress(\"SendSAS\") failed in sas.dll")?;

        type SendSasFn = unsafe extern "system" fn(BOOL);
        let send_sas =
            unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, SendSasFn>(proc) };
        unsafe {
            send_sas(BOOL(0));
        }
        info!("Triggered Windows SendSAS(FALSE) via sas.dll");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn classifies_win32_desktop_names() {
        assert_eq!(classify_desktop_name("Winlogon"), (true, true));
        assert_eq!(classify_desktop_name("winlogon"), (true, true));
        assert_eq!(classify_desktop_name("  Winlogon  "), (true, true));
        assert_eq!(classify_desktop_name("Screen-saver"), (true, false));
        assert_eq!(classify_desktop_name("ScreenSaver"), (true, false));
        assert_eq!(classify_desktop_name("Default"), (false, false));
        assert_eq!(classify_desktop_name(""), (false, false));

        assert!(is_winlogon_desktop_name("Winlogon"));
        assert!(is_winlogon_desktop_name("  winlogon "));
        assert!(!is_winlogon_desktop_name("Default"));
        assert!(!is_winlogon_desktop_name("Screen-saver"));
        assert!(!is_winlogon_desktop_name(""));
    }

    #[test]
    fn resolves_lock_state_across_system_and_user_modes() {
        // Non-SYSTEM user getting ERROR_ACCESS_DENIED on OpenInputDesktop during Winlogon/UAC.
        let denied = resolve_lock_state(None, true, Some(true), false, "Alice".to_string());
        assert!(denied.locked);
        assert!(denied.secure_desktop);
        assert_eq!(denied.desktop_name, "Winlogon");
        assert!(!denied.service_unlock_available);
        assert_eq!(denied.suggested_username, "Alice");

        // SYSTEM session agent directly inspecting Winlogon desktop.
        let sys_locked = resolve_lock_state(
            Some("Winlogon"),
            false,
            Some(true),
            true,
            "  Bob  ".to_string(),
        );
        assert!(sys_locked.locked);
        assert!(sys_locked.secure_desktop);
        assert_eq!(sys_locked.desktop_name, "Winlogon");
        assert!(sys_locked.service_unlock_available);
        assert_eq!(sys_locked.suggested_username, "Bob");

        // WTS reports locked even while desktop name briefly reads Default during transition.
        let wts_locked =
            resolve_lock_state(Some("Default"), false, Some(true), true, String::new());
        assert!(wts_locked.locked);
        assert!(!wts_locked.secure_desktop);
        assert_eq!(wts_locked.desktop_name, "Default");

        // Normal unlocked interactive desktop.
        let unlocked = resolve_lock_state(
            Some("Default"),
            false,
            Some(false),
            true,
            "Carol".to_string(),
        );
        assert!(!unlocked.locked);
        assert!(!unlocked.secure_desktop);
        assert_eq!(unlocked.desktop_name, "Default");
    }

    #[test]
    fn detects_ctrl_alt_del_and_ctrl_alt_backspace_sas_chords() {
        let ctrl_alt = mac_modifiers::CONTROL | mac_modifiers::OPTION;
        assert!(is_sas_key_chord(MAC_KEYCODE_FORWARD_DELETE, ctrl_alt));
        assert!(is_sas_key_chord(MAC_KEYCODE_BACKSPACE, ctrl_alt));

        // Missing modifier or extra modifier must NOT trigger SAS.
        assert!(!is_sas_key_chord(
            MAC_KEYCODE_FORWARD_DELETE,
            mac_modifiers::CONTROL
        ));
        assert!(!is_sas_key_chord(
            MAC_KEYCODE_FORWARD_DELETE,
            mac_modifiers::OPTION
        ));
        assert!(!is_sas_key_chord(
            MAC_KEYCODE_FORWARD_DELETE,
            ctrl_alt | mac_modifiers::SHIFT
        ));
        assert!(!is_sas_key_chord(
            MAC_KEYCODE_BACKSPACE,
            ctrl_alt | mac_modifiers::COMMAND
        ));
        // Unrelated key with Ctrl+Alt must NOT trigger SAS.
        assert!(!is_sas_key_chord(0, ctrl_alt));
    }

    #[test]
    fn tracker_deduplicates_identical_snapshots_and_emits_only_transitions() {
        let mut tracker = LockStateTracker::new();
        let unlocked = LockStateSnapshot {
            locked: false,
            secure_desktop: false,
            desktop_name: "Default".to_string(),
            service_unlock_available: true,
            suggested_username: "UserA".to_string(),
        };
        let locked = LockStateSnapshot {
            locked: true,
            secure_desktop: true,
            desktop_name: "Winlogon".to_string(),
            service_unlock_available: true,
            suggested_username: "UserA".to_string(),
        };

        assert_eq!(tracker.update(unlocked.clone()), Some(unlocked.clone()));
        assert_eq!(tracker.update(unlocked.clone()), None);
        assert_eq!(tracker.update(locked.clone()), Some(locked.clone()));
        assert_eq!(tracker.update(locked.clone()), None);
        assert_eq!(tracker.update(unlocked.clone()), Some(unlocked.clone()));
        assert_eq!(tracker.current(), Some(&unlocked));
    }

    #[test]
    fn monitor_emits_only_state_changes_and_stops_cleanly() {
        let sequence = [
            LockStateSnapshot::default(),
            LockStateSnapshot::default(),
            LockStateSnapshot {
                locked: true,
                secure_desktop: true,
                desktop_name: "Winlogon".to_string(),
                service_unlock_available: true,
                suggested_username: "DemoUser".to_string(),
            },
            LockStateSnapshot {
                locked: true,
                secure_desktop: true,
                desktop_name: "Winlogon".to_string(),
                service_unlock_available: true,
                suggested_username: "DemoUser".to_string(),
            },
            LockStateSnapshot::default(),
        ];

        let idx = Arc::new(Mutex::new(0usize));
        let idx_probe = Arc::clone(&idx);
        let emitted = Arc::new(Mutex::new(Vec::<LockStateSnapshot>::new()));
        let emitted_cb = Arc::clone(&emitted);

        let mut monitor = LockStateMonitor::start_with_probe(
            Duration::from_millis(5),
            move || {
                let mut i = idx_probe.lock().unwrap();
                let cur = sequence[(*i).min(sequence.len() - 1)].clone();
                if *i + 1 < sequence.len() {
                    *i += 1;
                }
                cur
            },
            move |snap| {
                emitted_cb.lock().unwrap().push(snap);
            },
        );

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if emitted.lock().unwrap().len() >= 3 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        monitor.stop();
        assert!(!monitor.is_running());

        let events = emitted.lock().unwrap();
        assert_eq!(events.len(), 3);
        assert!(!events[0].locked);
        assert!(events[1].locked);
        assert!(events[1].secure_desktop);
        assert!(!events[2].locked);
    }
}
