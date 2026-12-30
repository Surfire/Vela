//! Mac-parity Windows desktop interaction services:
//! - Foreground app & terminal/IDE classifier (`ActiveAppWatcher`, `is_terminal_or_ide_process`)
//!   driving `ControlMessage::ActiveAppChanged` with zero idle polling spam.
//! - Dedicated MTA background editable-focus prober (`EditableFocusProber`) with a fast-path
//!   `GetGUIThreadInfo` caret probe and a hard 80ms-bounded Windows UI Automation fallback
//!   driving `ControlMessage::TextInputFocus` (zero blocking on the input hot path).
//! - Focus-borrow arbitrator (`FocusArbitrator`) anchored to session-scoped Win32 Raw Input
//!   physical HID monitoring (`hDevice != NULL`, immune to synthetic `SendInput` / OS stalls)
//!   with a hardened `GetLastInputInfo` + in-flight-send fallback and 10-second renewable borrow
//!   lease driving `ControlMessage::FocusRequiredNotice`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use vela_protocol::ControlMessage;

/// Coalesced foreground-window check cadence when `ActiveAppWatcher` is active.
pub const ACTIVE_APP_POLL_INTERVAL_MS: u64 = 200;
/// Delay after a non-drag left-click release before probing focus so Win32 focus settles.
pub const FOCUS_SETTLE_DELAY_MS: u64 = 60;
/// Hard 80ms circuit-breaker timeout budget for `GetGUIThreadInfo` + UI Automation focus probes.
pub const FOCUS_PROBE_TIMEOUT_MS: u64 = 80;
/// Physical host HID activity within this window (ms) protects focus from accidental remote steals.
pub const LOCAL_HID_PROTECT_MS: u64 = 1_500;
/// Fallback grace window (ms) after Vela's own synthetic `SendInput` when Win32 Raw Input
/// monitoring is unavailable (sized to survive `>140ms` encoder/OS stalls without false drops).
pub const REMOTE_INPUT_GRACE_MS: u64 = 250;
/// Minimum Manhattan raw mouse delta (`|dx| + |dy|`) from a physical HID device required to
/// count as intentional human mouse motion (filters 1–3 count optical sensor desk vibration).
pub const RAW_MOUSE_JITTER_MIN_COUNTS: i32 = 4;
/// Active focus-borrow lease duration (ms) granted by explicit user confirmation and renewed on remote input.
pub const BORROW_LEASE_MS: u64 = 10_000;

/// Win32 UI Automation `UIA_EditControlTypeId` (`50004`).
pub const UIA_CONTROL_TYPE_EDIT: i32 = 50_004;
/// Win32 UI Automation `UIA_DocumentControlTypeId` (`50030`).
pub const UIA_CONTROL_TYPE_DOCUMENT: i32 = 50_030;

/// Known Windows terminal emulators, shells, and code IDEs where voice/multiline input must use
/// terminal-safe handling (never auto-submitting Enter and routing through Bracketed Paste).
const TERMINAL_OR_IDE_EXES: &[&str] = &[
    "windowsterminal.exe",
    "wt.exe",
    "powershell.exe",
    "pwsh.exe",
    "cmd.exe",
    "conhost.exe",
    "wezterm-gui.exe",
    "alacritty.exe",
    "mintty.exe",
    "wsl.exe",
    "putty.exe",
    "tabby.exe",
    "hyper.exe",
    "code.exe",
    "cursor.exe",
    "windsurf.exe",
    "idea64.exe",
    "clion64.exe",
    "pycharm64.exe",
    "devenv.exe",
    "zed.exe",
];

// ============================================================================
// A. Foreground App & Terminal Classifier
// ============================================================================

/// Snapshot of the currently focused desktop application matching `ControlMessage::ActiveAppChanged`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveAppInfo {
    pub bundle_id: String,
    pub app_name: String,
    pub is_terminal: bool,
}

impl ActiveAppInfo {
    pub fn to_control_message(&self) -> ControlMessage {
        ControlMessage::ActiveAppChanged {
            bundle_id: self.bundle_id.clone(),
            app_name: self.app_name.clone(),
            is_terminal: self.is_terminal,
        }
    }
}

/// Extracts the normalized lowercase executable leaf name from either a bare exe name or full path.
fn normalize_exe_leaf(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let leaf = trimmed
        .rsplit(['\\', '/'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(leaf.to_ascii_lowercase())
}

/// Pure-Rust classifier returning `true` for Windows terminals, shells, and code IDEs.
/// Accepts either a bare executable name (`"Code.exe"`) or a full path (`"C:\\...\\wt.exe"`).
pub fn is_terminal_or_ide_process(exe_name: &str) -> bool {
    let Some(leaf) = normalize_exe_leaf(exe_name) else {
        return false;
    };
    TERMINAL_OR_IDE_EXES.contains(&leaf.as_str())
}

/// Constructs an `ActiveAppInfo` from a full executable path or bare executable name.
pub fn active_app_from_exe_path(exe_path: &str) -> Option<ActiveAppInfo> {
    let trimmed = exe_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let leaf_raw = trimmed
        .rsplit(['\\', '/'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let bundle_id = leaf_raw.to_ascii_lowercase();
    let app_name = match leaf_raw.rfind('.') {
        Some(dot) if dot > 0 => leaf_raw[..dot].to_string(),
        _ => leaf_raw.to_string(),
    };
    let is_terminal = is_terminal_or_ide_process(&bundle_id);
    Some(ActiveAppInfo {
        bundle_id,
        app_name,
        is_terminal,
    })
}

/// Deduplicator ensuring `ActiveAppChanged` is emitted ONLY when the foreground app changes.
#[derive(Default, Debug)]
pub struct ActiveAppDedup {
    last: Option<ActiveAppInfo>,
}

impl ActiveAppDedup {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `Some(info)` only if `info` differs from the most recently observed app.
    pub fn observe(&mut self, info: ActiveAppInfo) -> Option<ActiveAppInfo> {
        if self.last.as_ref() == Some(&info) {
            return None;
        }
        self.last = Some(info.clone());
        Some(info)
    }

    pub fn reset(&mut self) {
        self.last = None;
    }
}

/// Queries the current foreground desktop application once (returns `None` on non-Windows).
pub fn query_foreground_app() -> Option<ActiveAppInfo> {
    #[cfg(windows)]
    {
        windows_impl::query_foreground_app_win32().map(|(_, _, info)| info)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

struct WatcherControl {
    running: Mutex<bool>,
    wake: Condvar,
}

/// Lightweight 200ms coalesced foreground app watcher (zero CPU when stopped, deduplicated emission).
pub struct ActiveAppWatcher {
    control: Arc<WatcherControl>,
    running_flag: Arc<AtomicBool>,
    join_handle: Mutex<Option<JoinHandle<()>>>,
}

impl Default for ActiveAppWatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl ActiveAppWatcher {
    pub fn new() -> Self {
        Self {
            control: Arc::new(WatcherControl {
                running: Mutex::new(false),
                wake: Condvar::new(),
            }),
            running_flag: Arc::new(AtomicBool::new(false)),
            join_handle: Mutex::new(None),
        }
    }

    pub fn is_running(&self) -> bool {
        self.running_flag.load(Ordering::SeqCst)
    }

    /// Starts observing foreground process transitions on a single lightweight background thread,
    /// calling `on_change` ONLY when the active application changes.
    pub fn start<F>(&self, on_change: F)
    where
        F: Fn(ActiveAppInfo) + Send + 'static,
    {
        if self.running_flag.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Ok(mut guard) = self.control.running.lock() {
            *guard = true;
        }

        let control = Arc::clone(&self.control);
        let running_flag = Arc::clone(&self.running_flag);
        let handle = std::thread::Builder::new()
            .name("vela-win-active-app".to_string())
            .spawn(move || {
                let mut dedup = ActiveAppDedup::new();
                #[cfg(windows)]
                let mut last_hwnd_pid: Option<(isize, u32)> = None;

                let poll_interval = Duration::from_millis(ACTIVE_APP_POLL_INTERVAL_MS);
                loop {
                    #[cfg(windows)]
                    {
                        if let Some((hwnd_raw, pid)) = windows_impl::foreground_hwnd_and_pid()
                            && last_hwnd_pid != Some((hwnd_raw, pid))
                        {
                            last_hwnd_pid = Some((hwnd_raw, pid));
                            if let Some(info) = windows_impl::app_info_from_pid(pid)
                                && let Some(changed) = dedup.observe(info)
                            {
                                on_change(changed);
                            }
                        }
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = (&mut dedup, &on_change);
                    }

                    let Ok(guard) = control.running.lock() else {
                        break;
                    };
                    if !*guard {
                        break;
                    }
                    let (guard_after, _) = match control.wake.wait_timeout(guard, poll_interval) {
                        Ok(res) => res,
                        Err(_) => break,
                    };
                    if !*guard_after {
                        break;
                    }
                }
                running_flag.store(false, Ordering::SeqCst);
            })
            .ok();

        if let Ok(mut slot) = self.join_handle.lock() {
            *slot = handle;
        }
    }

    /// Stops the background watcher thread promptly and joins it.
    pub fn stop(&self) {
        self.running_flag.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = self.control.running.lock() {
            *guard = false;
            self.control.wake.notify_all();
        }
        if let Ok(mut slot) = self.join_handle.lock()
            && let Some(handle) = slot.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for ActiveAppWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

// ============================================================================
// B. Async Editable Text Input Probe (Hard 80ms Circuit Breaker)
// ============================================================================

/// Result of an async editable focus probe matching `ControlMessage::TextInputFocus`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditableFocusResult {
    pub active: bool,
    pub y_norm: f32,
}

impl EditableFocusResult {
    pub fn to_control_message(&self) -> ControlMessage {
        ControlMessage::TextInputFocus {
            active: self.active,
            y_norm: self.y_norm,
        }
    }
}

/// Pure-Rust UIA editable element classifier.
///
/// Treats `Edit` / `Document` controls or elements supporting `TextPattern` / `ValuePattern` as
/// editable ONLY when `ValuePattern.IsReadOnly` is not `true`.
pub fn classify_uia_editable(
    control_type_id: i32,
    is_text_pattern_available: bool,
    is_value_pattern_available: bool,
    is_value_read_only: Option<bool>,
) -> bool {
    if is_value_read_only == Some(true) {
        return false;
    }
    control_type_id == UIA_CONTROL_TYPE_EDIT
        || control_type_id == UIA_CONTROL_TYPE_DOCUMENT
        || is_text_pattern_available
        || is_value_pattern_available
}

/// Computes normalized vertical focus position `y_norm` in `[0.0, 1.0]` inside `monitor_bounds`
/// `(left, top, width, height)`.
///
/// - For carets and single-line text boxes (`0 < rect_height <= 120`), uses `rect_bottom` so
///   Android IME viewport shifting keeps the caret / input line cleanly above the keyboard.
/// - For tall multiline document editors (`rect_height > 120`) containing `fallback_screen_y`,
///   anchors to `fallback_screen_y` (where the user actually clicked inside the editor).
/// - For empty/invalid rects (`rect_top >= rect_bottom`), falls back to `fallback_screen_y`.
pub fn normalize_focus_y(
    rect_top: i32,
    rect_bottom: i32,
    fallback_screen_y: i32,
    monitor_bounds: (i32, i32, i32, i32),
) -> f32 {
    let (_, mon_top, _, mon_height) = monitor_bounds;
    if mon_height <= 0 {
        return 0.5;
    }
    let target_y = if rect_bottom > rect_top {
        let rect_height = rect_bottom - rect_top;
        if rect_height <= 120 {
            rect_bottom
        } else if fallback_screen_y >= rect_top && fallback_screen_y <= rect_bottom {
            fallback_screen_y
        } else {
            rect_top + rect_height / 2
        }
    } else {
        fallback_screen_y
    };
    ((target_y - mon_top) as f32 / mon_height as f32).clamp(0.0, 1.0)
}

#[derive(Clone, Copy, Debug)]
struct FocusProbeRequest {
    screen_x: i32,
    screen_y: i32,
    monitor_bounds: (i32, i32, i32, i32),
    ready_at: Instant,
}

struct ProbeSlot {
    pending: Option<FocusProbeRequest>,
    shutdown: bool,
}

/// Dedicated single-thread background prober for editable text focus after left-click release.
///
/// Runs COM MTA (`CoInitializeEx(COINIT_MULTITHREADED)`) exclusively on its own worker thread,
/// coalescing rapid clicks and guaranteeing zero blocking on the input hot path.
pub struct EditableFocusProber {
    slot: Arc<(Mutex<ProbeSlot>, Condvar)>,
    settle_delay: Duration,
    join_handle: Mutex<Option<JoinHandle<()>>>,
}

impl EditableFocusProber {
    /// Starts the dedicated background probe worker thread.
    pub fn start<F>(on_result: F) -> Self
    where
        F: Fn(EditableFocusResult) + Send + 'static,
    {
        Self::start_internal(
            Duration::from_millis(FOCUS_SETTLE_DELAY_MS),
            Box::new(move |screen_x, screen_y, bounds| {
                #[cfg(windows)]
                {
                    // Note: Windows backend uses thread-local COM/UIA state initialized in the loop.
                    let _ = (screen_x, screen_y, bounds);
                    None
                }
                #[cfg(not(windows))]
                {
                    let y_norm = normalize_focus_y(0, 0, screen_y, bounds);
                    let _ = screen_x;
                    Some(EditableFocusResult {
                        active: false,
                        y_norm,
                    })
                }
            }),
            true,
            on_result,
        )
    }

    /// Starts a prober with a custom settle delay and probe function (used for deterministic tests).
    pub fn start_with_custom_probe<P, F>(settle_delay: Duration, probe_fn: P, on_result: F) -> Self
    where
        P: Fn(i32, i32, (i32, i32, i32, i32)) -> EditableFocusResult + Send + 'static,
        F: Fn(EditableFocusResult) + Send + 'static,
    {
        Self::start_internal(
            settle_delay,
            Box::new(move |x, y, bounds| Some(probe_fn(x, y, bounds))),
            false,
            on_result,
        )
    }

    #[allow(clippy::type_complexity)]
    fn start_internal<F>(
        settle_delay: Duration,
        custom_probe: Box<
            dyn Fn(i32, i32, (i32, i32, i32, i32)) -> Option<EditableFocusResult> + Send + 'static,
        >,
        use_native_win32: bool,
        on_result: F,
    ) -> Self
    where
        F: Fn(EditableFocusResult) + Send + 'static,
    {
        let slot = Arc::new((
            Mutex::new(ProbeSlot {
                pending: None,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let slot_bg = Arc::clone(&slot);
        let handle = std::thread::Builder::new()
            .name("vela-win-focus-probe".to_string())
            .spawn(move || {
                #[cfg(windows)]
                let mut win_state = if use_native_win32 {
                    Some(windows_impl::Win32FocusProbeState::init_mta())
                } else {
                    None
                };
                #[cfg(not(windows))]
                let _ = use_native_win32;

                let (lock, cv) = &*slot_bg;
                loop {
                    let req = {
                        let Ok(mut guard) = lock.lock() else {
                            break;
                        };
                        loop {
                            if guard.shutdown {
                                return;
                            }
                            match guard.pending {
                                None => {
                                    guard = match cv.wait(guard) {
                                        Ok(g) => g,
                                        Err(_) => return,
                                    };
                                }
                                Some(pending) => {
                                    let now = Instant::now();
                                    if now >= pending.ready_at {
                                        guard.pending = None;
                                        break pending;
                                    }
                                    let wait_for = pending.ready_at.saturating_duration_since(now);
                                    let Ok((g, _)) = cv.wait_timeout(guard, wait_for) else {
                                        return;
                                    };
                                    guard = g;
                                }
                            }
                        }
                    };

                    #[cfg(windows)]
                    let result = if let Some(state) = win_state.as_mut() {
                        state.probe_with_budget(
                            req.screen_x,
                            req.screen_y,
                            req.monitor_bounds,
                            Duration::from_millis(FOCUS_PROBE_TIMEOUT_MS),
                        )
                    } else {
                        custom_probe(req.screen_x, req.screen_y, req.monitor_bounds).unwrap_or(
                            EditableFocusResult {
                                active: false,
                                y_norm: normalize_focus_y(0, 0, req.screen_y, req.monitor_bounds),
                            },
                        )
                    };

                    #[cfg(not(windows))]
                    let result = custom_probe(req.screen_x, req.screen_y, req.monitor_bounds)
                        .unwrap_or(EditableFocusResult {
                            active: false,
                            y_norm: normalize_focus_y(0, 0, req.screen_y, req.monitor_bounds),
                        });

                    on_result(result);
                }
            })
            .ok();

        Self {
            slot,
            settle_delay,
            join_handle: Mutex::new(handle),
        }
    }

    /// Schedules an asynchronous focus probe after a non-drag left-click release.
    /// Never blocks the caller; rapid clicks coalesce into the latest click.
    pub fn probe_after_click(
        &self,
        screen_x: i32,
        screen_y: i32,
        monitor_bounds: (i32, i32, i32, i32),
    ) {
        let (lock, cv) = &*self.slot;
        if let Ok(mut guard) = lock.lock() {
            if guard.shutdown {
                return;
            }
            guard.pending = Some(FocusProbeRequest {
                screen_x,
                screen_y,
                monitor_bounds,
                ready_at: Instant::now() + self.settle_delay,
            });
            cv.notify_one();
        }
    }

    /// Shuts down the dedicated background worker thread cleanly.
    pub fn stop(&self) {
        let (lock, cv) = &*self.slot;
        if let Ok(mut guard) = lock.lock() {
            guard.shutdown = true;
            guard.pending = None;
            cv.notify_all();
        }
        if let Ok(mut handle_slot) = self.join_handle.lock()
            && let Some(handle) = handle_slot.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for EditableFocusProber {
    fn drop(&mut self) {
        self.stop();
    }
}

// ============================================================================
// C. Focus-Borrow Protection (`FocusArbitrator`)
// ============================================================================

/// Outcome of focus arbitration for an incoming remote click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusDecision {
    /// Safe to dispatch the remote click directly.
    Allow,
    /// Physical host HID was recently active; send `ControlMessage::FocusRequiredNotice` instead.
    RequireBorrow,
}

/// Lifts a 32-bit Win32 tick count (such as `LASTINPUTINFO.dwTime` from `GetTickCount`) onto
/// the 64-bit `GetTickCount64` timeline without 49.7-day wraparound glitches.
pub fn lift_u32_tick_to_u64(tick32: u32, now64: u64) -> u64 {
    let now32 = now64 as u32;
    let elapsed = u64::from(now32.wrapping_sub(tick32));
    now64.saturating_sub(elapsed)
}

/// Pure-Rust classifier for Win32 Raw Input (`WM_INPUT`) packets.
///
/// - `is_hardware_device`: `!raw.header.hDevice.is_invalid()` (`hDevice != NULL`).
///   Windows guarantees synthetic injections (`SendInput`, `SetCursorPos`, `keybd_event`,
///   `mouse_event`, display mode changes) carry `hDevice == NULL`, whereas real physical
///   USB/Bluetooth/PS2 mice, touchpads, and keyboards carry a kernel device handle.
/// - `is_keyboard`: any physical keyboard event immediately signals human activity.
/// - Mouse events: any button/wheel flag (`mouse_button_flags != 0`), absolute touch/pen input
///   (`mouse_is_absolute`), or relative movement with `|dx| + |dy| >= RAW_MOUSE_JITTER_MIN_COUNTS`
///   counts as real human input (filtering 1–3 count desk micro-vibrations).
pub fn classify_raw_input_hid_event(
    is_hardware_device: bool,
    is_keyboard: bool,
    mouse_is_absolute: bool,
    mouse_dx: i32,
    mouse_dy: i32,
    mouse_button_flags: u16,
) -> bool {
    if !is_hardware_device {
        return false;
    }
    if is_keyboard {
        return true;
    }
    if mouse_button_flags != 0 || mouse_is_absolute {
        return true;
    }
    mouse_dx
        .saturating_abs()
        .saturating_add(mouse_dy.saturating_abs())
        >= RAW_MOUSE_JITTER_MIN_COUNTS
}

/// Pure-Rust focus-arbitration decision core (fallback `GetLastInputInfo` path).
///
/// - Returns `FocusDecision::Allow` when `force_borrow` is true or an active borrow lease covers `now_tick_ms`.
/// - Returns `FocusDecision::RequireBorrow` when physical local human input occurred `< 1500ms` ago
///   (i.e. `last_input_tick_ms` advanced past `last_remote_tick_ms + REMOTE_INPUT_GRACE_MS`).
/// - Otherwise returns `FocusDecision::Allow`.
pub fn evaluate_click(
    last_input_tick_ms: u64,
    last_remote_tick_ms: u64,
    now_tick_ms: u64,
    force_borrow: bool,
    borrow_lease_until_ms: u64,
) -> FocusDecision {
    if force_borrow {
        return FocusDecision::Allow;
    }
    if borrow_lease_until_ms > 0 && now_tick_ms < borrow_lease_until_ms {
        return FocusDecision::Allow;
    }
    let is_local_human_input = if last_remote_tick_ms == 0 {
        last_input_tick_ms > 0
    } else {
        last_input_tick_ms > last_remote_tick_ms.saturating_add(REMOTE_INPUT_GRACE_MS)
    };
    if is_local_human_input && now_tick_ms.saturating_sub(last_input_tick_ms) < LOCAL_HID_PROTECT_MS
    {
        FocusDecision::RequireBorrow
    } else {
        FocusDecision::Allow
    }
}

/// Active session-scoped Win32 Raw Input physical HID monitor handle.
/// Dropping or stopping tears down the hidden message window and background thread immediately.
struct RawInputHidMonitor {
    #[cfg(windows)]
    stop_flag: Arc<AtomicBool>,
    #[cfg(windows)]
    thread_id: Arc<std::sync::atomic::AtomicU32>,
    #[cfg(windows)]
    join: Option<JoinHandle<()>>,
}

impl RawInputHidMonitor {
    fn stop(&mut self) {
        #[cfg(windows)]
        {
            self.stop_flag.store(true, Ordering::SeqCst);
            let tid = self.thread_id.load(Ordering::Acquire);
            if tid != 0 {
                windows_impl::post_quit_to_thread(tid);
            }
            if let Some(handle) = self.join.take() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for RawInputHidMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

/// RAII guard marking an in-flight synthetic `SendInput` operation on `FocusArbitrator`.
/// Ensures `last_remote_tick_ms` is stamped before AND after the OS syscall and prevents
/// concurrent `GetLastInputInfo()` probes from mistaking Vela's own blocked `SendInput` for
/// physical local HID activity.
pub struct RemoteSendGuard<'a> {
    arbitrator: &'a FocusArbitrator,
}

impl Drop for RemoteSendGuard<'_> {
    fn drop(&mut self) {
        self.arbitrator.end_remote_send();
    }
}

#[derive(Default, Debug)]
struct FocusArbitratorState {
    last_remote_tick_ms: u64,
    last_verified_local_hid_ms: u64,
    borrow_lease_until_ms: u64,
    raw_hid_monitor_active: bool,
    last_raw_hid_tick_ms: u64,
}

/// Thread-safe focus-borrow arbitrator anchored to session-scoped Win32 Raw Input physical HID
/// (`hDevice != NULL`) with a hardened `GetLastInputInfo` + in-flight-send fallback.
#[derive(Default)]
pub struct FocusArbitrator {
    state: Mutex<FocusArbitratorState>,
    in_flight_remote_sends: AtomicUsize,
    raw_hid_monitor: Mutex<Option<RawInputHidMonitor>>,
}

impl Drop for FocusArbitrator {
    fn drop(&mut self) {
        self.stop_raw_hid_monitor();
    }
}

impl FocusArbitrator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks the start of a synthetic `SendInput` operation on a worker thread.
    pub fn begin_remote_send(&self) {
        self.in_flight_remote_sends.fetch_add(1, Ordering::AcqRel);
        self.record_remote_send_complete_now();
    }

    /// Marks completion of a synthetic `SendInput` operation, stamping `last_remote_tick_ms`
    /// strictly BEFORE decrementing `in_flight_remote_sends` so concurrent readers never observe
    /// an unguarded post-`SendInput` `GetLastInputInfo()` bump.
    pub fn end_remote_send(&self) {
        self.record_remote_send_complete_now();
        let mut cur = self.in_flight_remote_sends.load(Ordering::Acquire);
        while cur > 0 {
            match self.in_flight_remote_sends.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(next) => cur = next,
            }
        }
    }

    /// Returns a panic-safe RAII guard covering a synthetic `SendInput` execution.
    pub fn remote_send_guard(&self) -> RemoteSendGuard<'_> {
        self.begin_remote_send();
        RemoteSendGuard { arbitrator: self }
    }

    /// Enables or disables authoritative Raw Input physical HID mode. When activated, clears any
    /// stale fallback `last_verified_local_hid_ms` latch.
    pub fn set_raw_hid_monitor_active(&self, active: bool) {
        if let Ok(mut st) = self.state.lock() {
            st.raw_hid_monitor_active = active;
            if active {
                st.last_verified_local_hid_ms = 0;
            }
        }
    }

    /// Returns `true` when Win32 Raw Input physical HID monitoring is live.
    pub fn is_raw_hid_monitor_active(&self) -> bool {
        self.state
            .lock()
            .map(|st| st.raw_hid_monitor_active)
            .unwrap_or(false)
    }

    /// Records a verified physical hardware HID event (`hDevice != NULL`) at `tick_ms`.
    pub fn record_raw_hid_activity(&self, tick_ms: u64) {
        if let Ok(mut st) = self.state.lock() {
            st.last_raw_hid_tick_ms = st.last_raw_hid_tick_ms.max(tick_ms);
        }
    }

    /// Starts the session-scoped Win32 Raw Input physical HID monitor (`RIDEV_INPUTSINK`).
    /// Idempotent across reconnects; zero threads or hooks when no session is active.
    pub fn start_raw_hid_monitor(self: &Arc<Self>) {
        self.stop_raw_hid_monitor();
        #[cfg(windows)]
        {
            let monitor = windows_impl::start_raw_hid_monitor(Arc::clone(self));
            if let Ok(mut guard) = self.raw_hid_monitor.lock() {
                *guard = Some(monitor);
            }
        }
    }

    /// Stops the session-scoped Win32 Raw Input physical HID monitor and joins its thread cleanly.
    pub fn stop_raw_hid_monitor(&self) {
        let taken = self
            .raw_hid_monitor
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        drop(taken);
        self.set_raw_hid_monitor_active(false);
    }

    /// Stamps `now_tick_ms` as Vela's own synthetic remote input so `GetLastInputInfo` updates
    /// within `REMOTE_INPUT_GRACE_MS` are not mistaken for local human HID activity.
    /// If a focus-borrow lease is currently active, extends it by `BORROW_LEASE_MS` (10s).
    pub fn record_remote_input(&self, now_tick_ms: u64) {
        if let Ok(mut st) = self.state.lock() {
            st.last_remote_tick_ms = st.last_remote_tick_ms.max(now_tick_ms);
            if st.borrow_lease_until_ms > 0 && now_tick_ms < st.borrow_lease_until_ms {
                st.borrow_lease_until_ms = now_tick_ms.saturating_add(BORROW_LEASE_MS);
            }
        }
    }

    /// Samples `last_input_tick_ms` (from `GetLastInputInfo`) *before* stamping `now_tick_ms` as
    /// synthetic remote input, latching `last_verified_local_hid_ms` whenever physical local HID
    /// occurred beyond the previous remote grace window.
    ///
    /// When Raw Input physical HID monitoring is active (`raw_hid_monitor_active == true`) or a
    /// synthetic `SendInput` is currently executing on a worker thread (`in_flight_remote_sends > 0`),
    /// skips the racy `GetLastInputInfo()` heuristic completely so synthetic input stalls can never
    /// self-poison `FocusArbitrator`.
    pub fn record_remote_input_with_lii(&self, last_input_tick_ms: u64, now_tick_ms: u64) {
        let in_flight = self.in_flight_remote_sends.load(Ordering::Acquire) > 0;
        if let Ok(mut st) = self.state.lock() {
            if !st.raw_hid_monitor_active && !in_flight {
                let is_local_human = if st.last_remote_tick_ms == 0 {
                    last_input_tick_ms > 0
                } else {
                    last_input_tick_ms
                        > st.last_remote_tick_ms.saturating_add(REMOTE_INPUT_GRACE_MS)
                };
                if is_local_human {
                    st.last_verified_local_hid_ms =
                        st.last_verified_local_hid_ms.max(last_input_tick_ms);
                }
            }
            st.last_remote_tick_ms = st.last_remote_tick_ms.max(now_tick_ms);
            if st.borrow_lease_until_ms > 0 && now_tick_ms < st.borrow_lease_until_ms {
                st.borrow_lease_until_ms = now_tick_ms.saturating_add(BORROW_LEASE_MS);
            }
        }
    }

    /// Convenience wrapper using the current OS monotonic tick clock (latching physical HID first on Windows).
    pub fn record_remote_input_now(&self) {
        #[cfg(windows)]
        {
            let now_ms = current_tick_ms();
            if self.is_raw_hid_monitor_active() {
                self.record_remote_input(now_ms);
            } else {
                let last_input_ms = windows_impl::last_input_tick_ms(now_ms).unwrap_or(0);
                self.record_remote_input_with_lii(last_input_ms, now_ms);
            }
        }
        #[cfg(not(windows))]
        {
            self.record_remote_input(current_tick_ms());
        }
    }

    /// Stamps `now_tick_ms` immediately AFTER a synthetic `SendInput` executes on the worker
    /// thread, advancing `last_remote_tick_ms` without re-sampling `GetLastInputInfo()` against
    /// our own just-injected event (eliminating async queue-delay false positives).
    pub fn record_remote_send_complete(&self, now_tick_ms: u64) {
        self.record_remote_input(now_tick_ms);
    }

    /// Convenience wrapper stamping `current_tick_ms()` immediately after `SendInput` completes.
    pub fn record_remote_send_complete_now(&self) {
        self.record_remote_input(current_tick_ms());
    }

    /// Grants a 10-second active focus-borrow lease starting at `now_tick_ms`.
    pub fn confirm_borrow(&self, now_tick_ms: u64) {
        if let Ok(mut st) = self.state.lock() {
            st.last_remote_tick_ms = st.last_remote_tick_ms.max(now_tick_ms);
            st.borrow_lease_until_ms = now_tick_ms.saturating_add(BORROW_LEASE_MS);
        }
    }

    /// Convenience wrapper granting a 10-second active borrow lease from the current OS tick clock.
    pub fn confirm_borrow_now(&self) {
        self.confirm_borrow(current_tick_ms());
    }

    /// Evaluates whether a remote click should proceed or require focus-borrow confirmation,
    /// using explicit tick inputs (deterministic and unit-testable on all platforms).
    pub fn check_click_at(
        &self,
        last_input_tick_ms: u64,
        now_tick_ms: u64,
        force_borrow: bool,
    ) -> FocusDecision {
        let Ok(st) = self.state.lock() else {
            return FocusDecision::Allow;
        };
        if force_borrow {
            return FocusDecision::Allow;
        }
        if st.borrow_lease_until_ms > 0 && now_tick_ms < st.borrow_lease_until_ms {
            return FocusDecision::Allow;
        }
        if st.raw_hid_monitor_active {
            return if st.last_raw_hid_tick_ms > 0
                && now_tick_ms.saturating_sub(st.last_raw_hid_tick_ms) < LOCAL_HID_PROTECT_MS
            {
                FocusDecision::RequireBorrow
            } else {
                FocusDecision::Allow
            };
        }
        if st.last_verified_local_hid_ms > 0
            && now_tick_ms.saturating_sub(st.last_verified_local_hid_ms) < LOCAL_HID_PROTECT_MS
        {
            return FocusDecision::RequireBorrow;
        }
        if self.in_flight_remote_sends.load(Ordering::Acquire) > 0 {
            return FocusDecision::Allow;
        }
        evaluate_click(
            last_input_tick_ms,
            st.last_remote_tick_ms,
            now_tick_ms,
            force_borrow,
            st.borrow_lease_until_ms,
        )
    }

    /// Evaluates a remote click against live Win32 Raw Input physical HID state (when active)
    /// or falls back to `GetLastInputInfo` + `GetTickCount64`.
    /// On non-Windows hosts returns `FocusDecision::Allow`.
    pub fn check_click(&self, force_borrow: bool) -> FocusDecision {
        #[cfg(windows)]
        {
            let now_ms = current_tick_ms();
            if self.is_raw_hid_monitor_active() {
                self.check_click_at(0, now_ms, force_borrow)
            } else {
                let last_input_ms = windows_impl::last_input_tick_ms(now_ms).unwrap_or(0);
                self.check_click_at(last_input_ms, now_ms, force_borrow)
            }
        }
        #[cfg(not(windows))]
        {
            let _ = force_borrow;
            FocusDecision::Allow
        }
    }
}

/// Returns the current monotonic millisecond tick count (`GetTickCount64` on Windows).
pub fn current_tick_ms() -> u64 {
    #[cfg(windows)]
    {
        windows_impl::get_tick_count_ms()
    }
    #[cfg(not(windows))]
    {
        static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let origin = *EPOCH.get_or_init(Instant::now);
        origin.elapsed().as_millis().min(u64::MAX as u128) as u64
    }
}

// ============================================================================
// Windows Native Implementation (`#[cfg(windows)]`)
// ============================================================================

#[cfg(windows)]
mod windows_impl {
    use super::{
        ActiveAppInfo, EditableFocusResult, FocusArbitrator, RawInputHidMonitor,
        active_app_from_exe_path, classify_raw_input_hid_event, classify_uia_editable,
        lift_u32_tick_to_u64, normalize_focus_y,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{
        CloseHandle, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::SystemInformation::GetTickCount64;
    use windows::Win32::System::Threading::{
        GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation6, IUIAutomationValuePattern,
        UIA_IsTextPatternAvailablePropertyId, UIA_IsValuePatternAvailablePropertyId,
        UIA_ValuePatternId,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows::Win32::UI::Input::{
        GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
        RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE,
        RegisterRawInputDevices,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GUITHREADINFO,
        GWLP_USERDATA, GetForegroundWindow, GetGUIThreadInfo, GetMessageW, GetWindowLongPtrW,
        GetWindowThreadProcessId, HWND_MESSAGE, MSG, PostThreadMessageW, RegisterClassExW,
        SetWindowLongPtrW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_INPUT, WM_QUIT,
        WNDCLASSEXW,
    };
    use windows::core::w;
    use windows_core::{Interface, PWSTR};

    const HID_USAGE_PAGE_GENERIC: u16 = 0x0001;
    const HID_USAGE_GENERIC_MOUSE: u16 = 0x0002;
    const HID_USAGE_GENERIC_KEYBOARD: u16 = 0x0006;

    pub fn get_tick_count_ms() -> u64 {
        unsafe { GetTickCount64() }
    }

    pub fn post_quit_to_thread(thread_id: u32) {
        unsafe {
            let _ = PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }

    struct RawHidWndCtx {
        arbitrator: Arc<FocusArbitrator>,
    }

    unsafe extern "system" fn raw_hid_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_INPUT {
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RawHidWndCtx;
            if !ptr.is_null() && lparam.0 != 0 {
                let hraw = HRAWINPUT(lparam.0 as *mut std::ffi::c_void);
                let mut raw: RAWINPUT = unsafe { std::mem::zeroed() };
                let mut size = std::mem::size_of::<RAWINPUT>() as u32;
                let read = unsafe {
                    GetRawInputData(
                        hraw,
                        RID_INPUT,
                        Some((&mut raw as *mut RAWINPUT).cast()),
                        &mut size,
                        std::mem::size_of::<RAWINPUTHEADER>() as u32,
                    )
                };
                if read != u32::MAX && read >= std::mem::size_of::<RAWINPUTHEADER>() as u32 {
                    let is_hw = !raw.header.hDevice.is_invalid();
                    let is_physical = if raw.header.dwType == RIM_TYPEKEYBOARD.0 {
                        classify_raw_input_hid_event(is_hw, true, false, 0, 0, 0)
                    } else if raw.header.dwType == RIM_TYPEMOUSE.0 {
                        let mouse = unsafe { raw.data.mouse };
                        let is_abs = (mouse.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0) != 0;
                        let btn_flags = unsafe { mouse.Anonymous.Anonymous.usButtonFlags };
                        classify_raw_input_hid_event(
                            is_hw,
                            false,
                            is_abs,
                            mouse.lLastX,
                            mouse.lLastY,
                            btn_flags,
                        )
                    } else {
                        false
                    };
                    if is_physical {
                        let ctx = unsafe { &*ptr };
                        ctx.arbitrator.record_raw_hid_activity(get_tick_count_ms());
                    }
                }
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    pub fn start_raw_hid_monitor(arbitrator: Arc<FocusArbitrator>) -> RawInputHidMonitor {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let thread_id = Arc::new(AtomicU32::new(0));
        let stop_bg = Arc::clone(&stop_flag);
        let tid_bg = Arc::clone(&thread_id);
        let join = std::thread::Builder::new()
            .name("vela-win-raw-hid".to_string())
            .spawn(move || {
                run_raw_hid_monitor_thread(arbitrator, stop_bg, tid_bg);
            })
            .ok();
        RawInputHidMonitor {
            stop_flag,
            thread_id,
            join,
        }
    }

    fn run_raw_hid_monitor_thread(
        arbitrator: Arc<FocusArbitrator>,
        stop_flag: Arc<AtomicBool>,
        thread_id_slot: Arc<AtomicU32>,
    ) {
        if stop_flag.load(Ordering::Acquire) {
            return;
        }
        // Attach to the live interactive input desktop when running under LocalSystem service.
        let _ = crate::lock_screen::switch_current_thread_to_input_desktop();

        let hinstance: HINSTANCE = match unsafe { GetModuleHandleW(None) } {
            Ok(h) => h.into(),
            Err(err) => {
                tracing::warn!(
                    "[vela-win-focus] Raw Input monitor GetModuleHandleW failed ({err}); falling back to GetLastInputInfo"
                );
                return;
            }
        };
        let cls = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(raw_hid_wnd_proc),
            hInstance: hinstance,
            lpszClassName: w!("VelaWinRawHidMonitor"),
            ..Default::default()
        };
        let _ = unsafe { RegisterClassExW(&cls) };

        let hwnd = match unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("VelaWinRawHidMonitor"),
                w!("Vela Raw HID Monitor"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinstance),
                None,
            )
        } {
            Ok(h) => h,
            Err(err) => {
                tracing::warn!(
                    "[vela-win-focus] Raw Input monitor CreateWindowExW(HWND_MESSAGE) failed ({err}); falling back to GetLastInputInfo"
                );
                return;
            }
        };

        let ctx_box = Box::new(RawHidWndCtx {
            arbitrator: Arc::clone(&arbitrator),
        });
        let ctx_ptr = Box::into_raw(ctx_box);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize);
        }

        let devices = [
            RAWINPUTDEVICE {
                usUsagePage: HID_USAGE_PAGE_GENERIC,
                usUsage: HID_USAGE_GENERIC_MOUSE,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: hwnd,
            },
            RAWINPUTDEVICE {
                usUsagePage: HID_USAGE_PAGE_GENERIC,
                usUsage: HID_USAGE_GENERIC_KEYBOARD,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: hwnd,
            },
        ];
        let registered = unsafe {
            RegisterRawInputDevices(&devices, std::mem::size_of::<RAWINPUTDEVICE>() as u32)
        };
        if let Err(err) = registered {
            tracing::warn!(
                "[vela-win-focus] RegisterRawInputDevices(RIDEV_INPUTSINK) failed ({err}); falling back to GetLastInputInfo"
            );
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
                drop(Box::from_raw(ctx_ptr));
            }
            return;
        }

        // Message queue now exists on this thread; publish tid before checking stop_flag so
        // concurrent `stop()` either posts `WM_QUIT` or is observed before `GetMessageW`.
        thread_id_slot.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
        if !stop_flag.load(Ordering::Acquire) {
            arbitrator.set_raw_hid_monitor_active(true);
            tracing::info!(
                "[vela-win-focus] Raw Input physical HID monitor active (hDevice!=NULL, jitter_min={})",
                super::RAW_MOUSE_JITTER_MIN_COUNTS
            );
            let mut msg = MSG::default();
            while !stop_flag.load(Ordering::Acquire) {
                let res = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                if res.0 <= 0 {
                    break;
                }
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }

        arbitrator.set_raw_hid_monitor_active(false);
        let remove_devices = [
            RAWINPUTDEVICE {
                usUsagePage: HID_USAGE_PAGE_GENERIC,
                usUsage: HID_USAGE_GENERIC_MOUSE,
                dwFlags: RIDEV_REMOVE,
                hwndTarget: HWND::default(),
            },
            RAWINPUTDEVICE {
                usUsagePage: HID_USAGE_PAGE_GENERIC,
                usUsage: HID_USAGE_GENERIC_KEYBOARD,
                dwFlags: RIDEV_REMOVE,
                hwndTarget: HWND::default(),
            },
        ];
        unsafe {
            let _ = RegisterRawInputDevices(
                &remove_devices,
                std::mem::size_of::<RAWINPUTDEVICE>() as u32,
            );
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
            drop(Box::from_raw(ctx_ptr));
        }
    }

    pub fn last_input_tick_ms(now64: u64) -> Option<u64> {
        let mut lii = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if unsafe { GetLastInputInfo(&mut lii).as_bool() } {
            Some(lift_u32_tick_to_u64(lii.dwTime, now64))
        } else {
            None
        }
    }

    pub fn foreground_hwnd_and_pid() -> Option<(isize, u32)> {
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == 0 {
            return None;
        }
        Some((hwnd.0 as isize, pid))
    }

    pub fn app_info_from_pid(pid: u32) -> Option<ActiveAppInfo> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR::from_raw(buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok()
        };
        unsafe {
            let _ = CloseHandle(handle);
        }
        if !ok || len == 0 {
            return None;
        }
        let full_path = String::from_utf16_lossy(&buf[..len as usize]);
        active_app_from_exe_path(&full_path)
    }

    pub fn query_foreground_app_win32() -> Option<(isize, u32, ActiveAppInfo)> {
        let (hwnd_raw, pid) = foreground_hwnd_and_pid()?;
        let info = app_info_from_pid(pid)?;
        Some((hwnd_raw, pid, info))
    }

    /// Thread-local COM MTA + cached `IUIAutomation` handle owned exclusively by the probe worker thread.
    pub struct Win32FocusProbeState {
        com_initialized: bool,
        automation: Option<IUIAutomation>,
    }

    impl Win32FocusProbeState {
        pub fn init_mta() -> Self {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let com_initialized = hr.is_ok();
            let automation = if com_initialized {
                create_ui_automation()
            } else {
                None
            };
            Self {
                com_initialized,
                automation,
            }
        }

        pub fn probe_with_budget(
            &mut self,
            _screen_x: i32,
            screen_y: i32,
            monitor_bounds: (i32, i32, i32, i32),
            budget: Duration,
        ) -> EditableFocusResult {
            let deadline = Instant::now() + budget;
            let fallback_y = normalize_focus_y(0, 0, screen_y, monitor_bounds);

            // Step 1: Ultra-fast Win32 GetGUIThreadInfo caret check (microseconds, zero COM).
            if let Some(caret_y_norm) = probe_gui_thread_caret(screen_y, monitor_bounds) {
                return EditableFocusResult {
                    active: true,
                    y_norm: caret_y_norm,
                };
            }

            if Instant::now() >= deadline {
                return EditableFocusResult {
                    active: false,
                    y_norm: fallback_y,
                };
            }

            // Step 2: Windows UI Automation focused element check (bounded by 80ms UIA timeout + wall-clock deadline).
            if self.automation.is_none() && self.com_initialized {
                self.automation = create_ui_automation();
            }
            let Some(uia) = self.automation.as_ref() else {
                return EditableFocusResult {
                    active: false,
                    y_norm: fallback_y,
                };
            };

            let Ok(elem) = (unsafe { uia.GetFocusedElement() }) else {
                return EditableFocusResult {
                    active: false,
                    y_norm: fallback_y,
                };
            };
            if Instant::now() >= deadline {
                return EditableFocusResult {
                    active: false,
                    y_norm: fallback_y,
                };
            }

            let ctrl_type = unsafe { elem.CurrentControlType() }
                .map(|c| c.0)
                .unwrap_or(0);
            if Instant::now() >= deadline {
                return EditableFocusResult {
                    active: false,
                    y_norm: fallback_y,
                };
            }

            let is_text_pattern = unsafe {
                elem.GetCurrentPropertyValue(UIA_IsTextPatternAvailablePropertyId)
                    .ok()
                    .and_then(|v| bool::try_from(&v).ok())
                    .unwrap_or(false)
            };
            if Instant::now() >= deadline {
                return EditableFocusResult {
                    active: false,
                    y_norm: fallback_y,
                };
            }

            let is_value_pattern = unsafe {
                elem.GetCurrentPropertyValue(UIA_IsValuePatternAvailablePropertyId)
                    .ok()
                    .and_then(|v| bool::try_from(&v).ok())
                    .unwrap_or(false)
            };
            if Instant::now() >= deadline {
                return EditableFocusResult {
                    active: false,
                    y_norm: fallback_y,
                };
            }

            let is_read_only = if is_value_pattern {
                unsafe {
                    elem.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                        .ok()
                        .and_then(|pat| pat.CurrentIsReadOnly().ok())
                        .map(|b| b.as_bool())
                }
            } else {
                None
            };

            let active =
                classify_uia_editable(ctrl_type, is_text_pattern, is_value_pattern, is_read_only);
            let y_norm = if active && Instant::now() < deadline {
                match unsafe { elem.CurrentBoundingRectangle() } {
                    Ok(rect) => normalize_focus_y(rect.top, rect.bottom, screen_y, monitor_bounds),
                    Err(_) => fallback_y,
                }
            } else {
                fallback_y
            };

            EditableFocusResult { active, y_norm }
        }
    }

    impl Drop for Win32FocusProbeState {
        fn drop(&mut self) {
            self.automation = None;
            if self.com_initialized {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    fn create_ui_automation() -> Option<IUIAutomation> {
        let uia: IUIAutomation = unsafe {
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))
        }
        .ok()?;
        // Configure OS-level 80ms UIA transaction & connection timeouts when IUIAutomation6 is available.
        if let Ok(uia6) = uia.cast::<IUIAutomation6>() {
            let timeout_ms = super::FOCUS_PROBE_TIMEOUT_MS as u32;
            unsafe {
                let _ = uia6.SetConnectionTimeout(timeout_ms);
                let _ = uia6.SetTransactionTimeout(timeout_ms);
            }
        }
        Some(uia)
    }

    fn probe_gui_thread_caret(
        fallback_screen_y: i32,
        monitor_bounds: (i32, i32, i32, i32),
    ) -> Option<f32> {
        let fg: HWND = unsafe { GetForegroundWindow() };
        if fg.0.is_null() {
            return None;
        }
        let tid = unsafe { GetWindowThreadProcessId(fg, None) };
        if tid == 0 {
            return None;
        }
        let mut gti = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetGUIThreadInfo(tid, &mut gti) }.ok()?;
        if gti.hwndCaret.0.is_null() {
            return None;
        }
        let has_caret_rect =
            gti.rcCaret.right > gti.rcCaret.left || gti.rcCaret.bottom > gti.rcCaret.top;
        if !has_caret_rect {
            return None;
        }
        let mut top_pt = POINT {
            x: gti.rcCaret.left,
            y: gti.rcCaret.top,
        };
        let mut bot_pt = POINT {
            x: gti.rcCaret.right,
            y: gti.rcCaret.bottom,
        };
        let ok_top = unsafe { ClientToScreen(gti.hwndCaret, &mut top_pt).as_bool() };
        let ok_bot = unsafe { ClientToScreen(gti.hwndCaret, &mut bot_pt).as_bool() };
        if ok_top && ok_bot {
            Some(normalize_focus_y(
                top_pt.y,
                bot_pt.y,
                fallback_screen_y,
                monitor_bounds,
            ))
        } else {
            Some(normalize_focus_y(0, 0, fallback_screen_y, monitor_bounds))
        }
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn classifies_all_windows_terminals_and_ides_case_insensitively() {
        let expected_terminals = [
            "windowsterminal.exe",
            "WindowsTerminal.exe",
            r"C:\Program Files\WindowsApps\wt.exe",
            "powershell.exe",
            "PWSH.EXE",
            "cmd.exe",
            "conhost.exe",
            "wezterm-gui.exe",
            "alacritty.exe",
            "mintty.exe",
            "wsl.exe",
            "putty.exe",
            "tabby.exe",
            "hyper.exe",
            r"C:\Users\user\AppData\Local\Programs\Microsoft VS Code\Code.exe",
            "cursor.exe",
            "windsurf.exe",
            "idea64.exe",
            "clion64.exe",
            "pycharm64.exe",
            "devenv.exe",
            "zed.exe",
        ];
        for exe in expected_terminals {
            assert!(
                is_terminal_or_ide_process(exe),
                "expected {exe} to be classified as terminal/IDE"
            );
        }

        let non_terminals = [
            "",
            "   ",
            "chrome.exe",
            "msedge.exe",
            "notepad.exe",
            "explorer.exe",
            "WeChat.exe",
            r"C:\Windows\System32\calc.exe",
            "code-helper.exe",
        ];
        for exe in non_terminals {
            assert!(
                !is_terminal_or_ide_process(exe),
                "expected {exe} NOT to be classified as terminal/IDE"
            );
        }
    }

    #[test]
    fn active_app_info_extracts_name_and_deduplicates_transitions() {
        let code = active_app_from_exe_path(r"C:\Program Files\VS Code\Code.exe").unwrap();
        assert_eq!(code.bundle_id, "code.exe");
        assert_eq!(code.app_name, "Code");
        assert!(code.is_terminal);
        assert_eq!(
            code.to_control_message(),
            ControlMessage::ActiveAppChanged {
                bundle_id: "code.exe".to_string(),
                app_name: "Code".to_string(),
                is_terminal: true,
            }
        );

        let chrome =
            active_app_from_exe_path(r"C:\Program Files\Google\Chrome\chrome.exe").unwrap();
        assert_eq!(chrome.bundle_id, "chrome.exe");
        assert_eq!(chrome.app_name, "chrome");
        assert!(!chrome.is_terminal);

        let mut dedup = ActiveAppDedup::new();
        assert_eq!(dedup.observe(code.clone()), Some(code.clone()));
        assert_eq!(dedup.observe(code.clone()), None);
        assert_eq!(dedup.observe(chrome.clone()), Some(chrome.clone()));
        assert_eq!(dedup.observe(chrome), None);
        assert_eq!(dedup.observe(code.clone()), Some(code));
    }

    #[test]
    fn active_app_watcher_starts_and_stops_cleanly() {
        let watcher = ActiveAppWatcher::new();
        assert!(!watcher.is_running());
        watcher.start(|_info| {});
        assert!(watcher.is_running());
        watcher.stop();
        assert!(!watcher.is_running());
    }

    #[test]
    fn uia_classifier_handles_edit_document_patterns_and_readonly() {
        assert!(classify_uia_editable(
            UIA_CONTROL_TYPE_EDIT,
            false,
            false,
            None
        ));
        assert!(classify_uia_editable(
            UIA_CONTROL_TYPE_DOCUMENT,
            true,
            false,
            None
        ));
        assert!(classify_uia_editable(50_000, true, false, None));
        assert!(classify_uia_editable(50_000, false, true, Some(false)));

        // Read-only ValuePattern must always reject IME popup, even on Edit control type.
        assert!(!classify_uia_editable(
            UIA_CONTROL_TYPE_EDIT,
            true,
            true,
            Some(true)
        ));
        assert!(!classify_uia_editable(50_000, false, true, Some(true)));
        // Generic non-text control (e.g. Button = 50000) without patterns.
        assert!(!classify_uia_editable(50_000, false, false, None));
    }

    #[test]
    fn normalize_focus_y_handles_carets_tall_editors_and_multi_monitor_offsets() {
        let mon = (1920, 100, 1920, 1000);
        // Caret/single-line box: uses rect_bottom.
        let y_caret = normalize_focus_y(580, 600, 590, mon);
        assert!((y_caret - 0.5).abs() < 1e-4);

        // Large multiline document editor: anchors to click screen_y inside rect.
        let y_doc = normalize_focus_y(150, 1050, 350, mon);
        assert!((y_doc - 0.25).abs() < 1e-4);

        // Empty rect falls back to click screen_y and clamps to [0, 1].
        let y_empty = normalize_focus_y(0, 0, 1500, mon);
        assert_eq!(y_empty, 1.0);
        assert_eq!(normalize_focus_y(0, 0, 500, (0, 0, 0, 0)), 0.5);
    }

    #[test]
    fn editable_focus_prober_coalesces_rapid_clicks_without_blocking() {
        let (tx, rx) = mpsc::channel();
        let prober = EditableFocusProber::start_with_custom_probe(
            Duration::from_millis(25),
            move |_x, y, bounds| EditableFocusResult {
                active: true,
                y_norm: normalize_focus_y(0, 0, y, bounds),
            },
            move |res| {
                let _ = tx.send(res);
            },
        );

        let bounds = (0, 0, 1920, 1000);
        // Fire 3 rapid clicks: first two should coalesce into the third (y = 800 -> 0.8).
        prober.probe_after_click(100, 200, bounds);
        prober.probe_after_click(100, 400, bounds);
        prober.probe_after_click(100, 800, bounds);

        let res = rx
            .recv_timeout(Duration::from_millis(500))
            .expect("expected coalesced focus probe result");
        assert!(res.active);
        assert!((res.y_norm - 0.8).abs() < 1e-4);
        assert_eq!(
            res.to_control_message(),
            ControlMessage::TextInputFocus {
                active: true,
                y_norm: res.y_norm,
            }
        );

        // Confirm no stale duplicate results arrive from coalesced clicks.
        assert!(rx.recv_timeout(Duration::from_millis(80)).is_err());
        prober.stop();
    }

    #[test]
    fn focus_arbitrator_protects_local_hid_ignores_synthetic_and_renews_borrow_lease() {
        // Recent physical human input (<1500ms) with no remote stamp -> RequireBorrow.
        assert_eq!(
            evaluate_click(10_000, 0, 10_500, false, 0),
            FocusDecision::RequireBorrow
        );
        // Idle host (>=1500ms since local HID) -> Allow.
        assert_eq!(
            evaluate_click(10_000, 0, 11_500, false, 0),
            FocusDecision::Allow
        );

        let arb = FocusArbitrator::new();
        // Remote synthetic input at t=20_000: GetLastInputInfo advances within REMOTE_INPUT_GRACE_MS -> Allow!
        arb.record_remote_input(20_000);
        assert_eq!(
            arb.check_click_at(20_050, 20_100, false),
            FocusDecision::Allow
        );
        assert_eq!(
            arb.check_click_at(20_000 + REMOTE_INPUT_GRACE_MS, 20_300, false),
            FocusDecision::Allow
        );

        // Human physically moves mouse past +REMOTE_INPUT_GRACE_MS -> RequireBorrow!
        let local_move_ts = 20_000 + REMOTE_INPUT_GRACE_MS + 1;
        assert_eq!(
            arb.check_click_at(local_move_ts, local_move_ts + 100, false),
            FocusDecision::RequireBorrow
        );

        // Force borrow bypasses immediately.
        assert_eq!(
            arb.check_click_at(local_move_ts, local_move_ts + 100, true),
            FocusDecision::Allow
        );

        // Confirm borrow at t=20_500 grants a 10_000ms lease (until t=30_500).
        arb.confirm_borrow(20_500);
        assert_eq!(
            arb.check_click_at(25_000, 25_100, false),
            FocusDecision::Allow
        );

        // Remote input at t=29_000 extends active lease to t=39_000.
        arb.record_remote_input(29_000);
        assert_eq!(
            arb.check_click_at(35_000, 35_100, false),
            FocusDecision::Allow
        );

        // After extended lease expires (t=39_000) and human moves at t=39_300 -> RequireBorrow again.
        assert_eq!(
            arb.check_click_at(39_300, 39_500, false),
            FocusDecision::RequireBorrow
        );
    }

    #[test]
    fn lift_u32_tick_handles_49_day_wraparound() {
        let now64 = (1u64 << 32) + 50; // low 32 bits = 50
        let tick32_before_wrap = u32::MAX - 99; // 150ms earlier
        let lifted = lift_u32_tick_to_u64(tick32_before_wrap, now64);
        assert_eq!(now64 - lifted, 150);
    }

    #[test]
    fn fast_remote_pointer_moves_do_not_self_poison_local_hid_protection() {
        let arb = FocusArbitrator::new();
        // Remote input at t=10_000
        arb.record_remote_input_with_lii(0, 10_000);
        // Physical human moves Windows mouse at t=10_500 (> 10_000 + REMOTE_INPUT_GRACE_MS).
        // 5ms later a remote FastInput arrives at t=10_505 and calls record_remote_input_with_lii
        // BEFORE stamping SendInput: it MUST latch local HID = 10_500!
        arb.record_remote_input_with_lii(10_500, 10_505);
        // Even though SendInput subsequently bumped GetLastInputInfo to t=10_506 (within grace of
        // last_remote_tick_ms=10_505), check_click_at MUST still return RequireBorrow during 1500ms!
        assert_eq!(
            arb.check_click_at(10_506, 10_600, false),
            FocusDecision::RequireBorrow
        );
        // Once 1500ms elapse after t=10_500 with no new physical HID -> Allow again.
        assert_eq!(
            arb.check_click_at(10_506, 12_050, false),
            FocusDecision::Allow
        );
    }

    #[test]
    fn post_send_worker_stamping_prevents_false_local_hid_drop_under_queue_delay() {
        let arb = FocusArbitrator::new();
        // 1. Ingress enqueues remote input at t=10_000 (initial LII=0).
        arb.record_remote_input_with_lii(0, 10_000);
        // 2. Worker queue stalls 300ms (> REMOTE_INPUT_GRACE_MS) before executing SendInput.
        //    Right BEFORE SendInput at t=10_300, GetLastInputInfo is still 10_000 (no human HID).
        arb.record_remote_input_with_lii(10_000, 10_300);
        // 3. SendInput executes at t=10_300..10_305 and bumps GetLastInputInfo to 10_305.
        //    Worker immediately stamps post-SendInput completion at t=10_305.
        arb.record_remote_send_complete(10_305);
        // 4. Subsequent remote click at t=10_315 sees LII=10_305 <= 10_305+grace -> MUST Allow!
        assert_eq!(
            arb.check_click_at(10_305, 10_315, false),
            FocusDecision::Allow,
            "worker post-SendInput stamp must prevent queue delay from triggering 1500ms drop"
        );

        // 5. Even if SendInput itself blocks 310ms (10_400 -> 10_710), post-send stamp still allows.
        arb.record_remote_input_with_lii(10_305, 10_400);
        arb.record_remote_send_complete(10_710);
        assert_eq!(
            arb.check_click_at(10_710, 10_720, false),
            FocusDecision::Allow
        );

        // 6. Real physical human mouse movement past grace (at t=11_050 while
        //    last_remote_tick_ms=10_710) is STILL latched before SendInput at t=11_080!
        arb.record_remote_input_with_lii(11_050, 11_080);
        arb.record_remote_send_complete(11_085);
        assert_eq!(
            arb.check_click_at(11_085, 11_100, false),
            FocusDecision::RequireBorrow,
            "genuine physical HID during queue delay must still trigger RequireBorrow"
        );
    }

    #[test]
    fn exam_rc5_raw_input_hid_distinguishes_physical_vs_synthetic_and_desk_jitter() {
        // Synthetic input (SendInput / SetCursorPos / ChangeDisplaySettingsExW): hDevice == NULL -> ALWAYS false!
        assert!(!classify_raw_input_hid_event(false, true, false, 0, 0, 0));
        assert!(!classify_raw_input_hid_event(
            false, false, false, 120, -80, 0x01
        ));
        assert!(!classify_raw_input_hid_event(
            false, false, true, 32768, 32768, 0
        ));

        // Physical mouse optical-sensor desk vibration (|dx| + |dy| < 4, no buttons, relative) -> ignored!
        assert!(!classify_raw_input_hid_event(true, false, false, 0, 0, 0));
        assert!(!classify_raw_input_hid_event(true, false, false, 1, -2, 0));
        assert!(!classify_raw_input_hid_event(true, false, false, -3, 0, 0));

        // Genuine physical mouse motion (>= 4 counts), button/wheel, absolute touch, or physical keyboard -> true!
        assert!(classify_raw_input_hid_event(true, false, false, 4, 0, 0));
        assert!(classify_raw_input_hid_event(true, false, false, -2, 2, 0));
        assert!(classify_raw_input_hid_event(true, false, false, 0, 0, 0x01));
        assert!(classify_raw_input_hid_event(true, false, true, 0, 0, 0));
        assert!(classify_raw_input_hid_event(true, true, false, 0, 0, 0));
    }

    #[test]
    fn exam_rc5_focus_drops_143ms_send_input_stall_never_self_poisons() {
        // Reproduces v0.9.0-rc.5 live field log (2026-12-30T09:16:47Z & 09:23:29Z):
        // Nobody touched the Windows physical mouse/keyboard, yet a 143.9ms OS/encoder stall
        // caused SendInput to bump GetLastInputInfo >80ms after last_remote_tick_ms, poisoning
        // FocusArbitrator for 1500ms and silently dropping 53/105 FastInput PointerDelta packets!

        // Case A: Authoritative Raw Input physical HID monitor active -> completely immune to ANY
        // GetLastInputInfo() jump (144ms, 900ms, or 5000ms) while still blocking real physical HID!
        let arb_raw = FocusArbitrator::new();
        arb_raw.set_raw_hid_monitor_active(true);
        arb_raw.record_remote_input_with_lii(10_000, 10_000);
        // Simulate 144ms and 900ms GetLastInputInfo() bumps from synthetic SendInput / VDD mode change:
        arb_raw.record_remote_input_with_lii(10_144, 10_145);
        assert_eq!(
            arb_raw.check_click_at(10_144, 10_150, false),
            FocusDecision::Allow,
            "Raw Input mode must never false-trigger RequireBorrow on synthetic GetLastInputInfo stall"
        );
        arb_raw.record_remote_input_with_lii(11_050, 11_055);
        assert_eq!(
            arb_raw.check_click_at(11_050, 11_060, false),
            FocusDecision::Allow
        );
        // Now a REAL physical human touches the Windows mouse at t=12_000 -> immediate RequireBorrow for 1500ms!
        arb_raw.record_raw_hid_activity(12_000);
        assert_eq!(
            arb_raw.check_click_at(12_000, 12_200, false),
            FocusDecision::RequireBorrow
        );
        assert_eq!(
            arb_raw.check_click_at(12_000, 13_500, false),
            FocusDecision::Allow
        );

        // Case B: Fallback GetLastInputInfo path (when Raw Input unavailable) survives 144ms stall!
        let arb_fallback = FocusArbitrator::new();
        arb_fallback.record_remote_input_with_lii(0, 10_000);
        arb_fallback.record_remote_input_with_lii(10_144, 10_145);
        assert_eq!(
            arb_fallback.check_click_at(10_144, 10_150, false),
            FocusDecision::Allow,
            "Fallback path must tolerate 144ms OS/encoder stall without latching false local HID"
        );
    }

    #[test]
    fn exam_rc5_in_flight_remote_send_guard_prevents_concurrent_race() {
        // Reproduces concurrent Tokio ingress probing GetLastInputInfo() while Win32InputWorker
        // or ClipboardWorker is mid-SendInput (which stalled > REMOTE_INPUT_GRACE_MS = 250ms).
        let arb = FocusArbitrator::new();
        arb.record_remote_input(10_000);

        {
            let _guard = arb.remote_send_guard();
            // SendInput stalled 400ms and bumped GetLastInputInfo to 10_400 before returning:
            // concurrent ingress calls record_remote_input_with_lii & check_click_at mid-syscall.
            arb.record_remote_input_with_lii(10_400, 10_405);
            assert_eq!(
                arb.check_click_at(10_400, 10_405, false),
                FocusDecision::Allow,
                "in-flight RemoteSendGuard must prevent concurrent self-poisoning during stalled SendInput"
            );
        }

        // Guard dropped: no false local HID was latched!
        assert_eq!(
            arb.check_click_at(10_400, 10_450, false),
            FocusDecision::Allow
        );
    }
}
