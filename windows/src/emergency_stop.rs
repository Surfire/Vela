//! Session-scoped `Double-Esc` emergency stop detector and Windows hook/poller.
//!
//! Hard engineering invariants:
//! - Mounted ONLY while an Agent session is active (0 hooks, 0 threads, 0 CPU when idle or
//!   during normal non-agent screen sharing).
//! - Ignores key auto-repeat (requires rising key-up -> key-down edges) and ignores synthetic
//!   injected `Esc` keys (`LLKHF_INJECTED`) so remote agent input cannot self-trigger.
//! - Cleanly unhooks and joins its background thread on session disconnect / drop.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Default maximum interval between two physical `Esc` key presses to trigger emergency stop.
pub const DEFAULT_DOUBLE_ESC_WINDOW: Duration = Duration::from_millis(450);

/// Wire error code sent in `ControlMessage::AgentError` before closing the QUIC session.
pub const EMERGENCY_STOP_ERROR_CODE: &str = "EMERGENCY_STOP";

/// Wire error message sent in `ControlMessage::AgentError` before closing the QUIC session.
pub const EMERGENCY_STOP_ERROR_MESSAGE: &str = "Double-Esc emergency stop";

/// Pure cross-platform edge detector for physical `Double-Esc` emergency stop.
#[derive(Debug, Clone)]
pub struct DoubleEscDetector {
    window: Duration,
    last_esc_down: Option<Instant>,
    esc_currently_down: bool,
}

impl Default for DoubleEscDetector {
    fn default() -> Self {
        Self::new(DEFAULT_DOUBLE_ESC_WINDOW)
    }
}

impl DoubleEscDetector {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            last_esc_down: None,
            esc_currently_down: false,
        }
    }

    pub fn window(&self) -> Duration {
        self.window
    }

    pub fn reset(&mut self) {
        self.last_esc_down = None;
        self.esc_currently_down = false;
    }

    /// Processes a physical `Esc` state transition (`is_down = true` on key-down, `false` on
    /// key-up). Repeated `is_down = true` events while already held (OS key repeat) are ignored.
    ///
    /// Returns `true` strictly on the second rising key-down edge within `self.window`.
    pub fn on_esc_state(&mut self, is_down: bool, now: Instant) -> bool {
        if !is_down {
            self.esc_currently_down = false;
            return false;
        }
        if self.esc_currently_down {
            // Key auto-repeat while Esc is held down; never false-trigger.
            return false;
        }
        self.esc_currently_down = true;
        self.record_rising_edge(now)
    }

    /// Processes an explicit non-repeat rising `Esc` press event.
    pub fn on_esc_press(&mut self, now: Instant) -> bool {
        self.esc_currently_down = true;
        self.record_rising_edge(now)
    }

    fn record_rising_edge(&mut self, now: Instant) -> bool {
        if let Some(prev) = self.last_esc_down
            && now.saturating_duration_since(prev) <= self.window
        {
            self.last_esc_down = None;
            return true;
        }
        self.last_esc_down = Some(now);
        false
    }
}

/// Active session-scoped `Double-Esc` monitor handle.
/// Dropping this handle tears down any OS keyboard hook / poller thread immediately.
pub struct EmergencyStopMonitor {
    stop_flag: Arc<AtomicBool>,
    #[cfg(windows)]
    thread_id: Arc<std::sync::atomic::AtomicU32>,
    #[cfg(windows)]
    join: Option<std::thread::JoinHandle<()>>,
}

impl EmergencyStopMonitor {
    /// Starts the session-scoped `Double-Esc` monitor.
    ///
    /// On Windows, installs a low-level keyboard hook (`WH_KEYBOARD_LL`) on a dedicated
    /// message-pump thread (zero polling CPU while active), falling back to a lightweight 10ms
    /// `GetAsyncKeyState(VK_ESCAPE)` edge poller if hook installation is unavailable (e.g.
    /// restricted desktop / Session 0). Invokes `on_trigger` at most once.
    pub fn start<F>(on_trigger: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        let stop_flag = Arc::new(AtomicBool::new(false));
        #[cfg(windows)]
        {
            let thread_id = Arc::new(std::sync::atomic::AtomicU32::new(0));
            let stop_bg = Arc::clone(&stop_flag);
            let tid_bg = Arc::clone(&thread_id);
            let trigger_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(on_trigger);
            let join = std::thread::Builder::new()
                .name("vela-win-double-esc".to_string())
                .spawn(move || {
                    windows_impl::run_monitor_thread(stop_bg, tid_bg, trigger_cb);
                })
                .ok();
            Self {
                stop_flag,
                thread_id,
                join,
            }
        }
        #[cfg(not(windows))]
        {
            let _ = on_trigger;
            Self { stop_flag }
        }
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        #[cfg(windows)]
        {
            windows_impl::clear_hook_state();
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

impl Drop for EmergencyStopMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{DEFAULT_DOUBLE_ESC_WINDOW, DoubleEscDetector};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetMessageW, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, PostThreadMessageW,
        SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT,
        WM_SYSKEYDOWN, WM_SYSKEYUP,
    };

    struct HookState {
        detector: DoubleEscDetector,
        triggered: bool,
        stop_flag: Arc<AtomicBool>,
        on_trigger: Arc<dyn Fn() + Send + Sync>,
    }

    static ACTIVE_HOOK_STATE: Mutex<Option<HookState>> = Mutex::new(None);

    pub fn clear_hook_state() {
        if let Ok(mut guard) = ACTIVE_HOOK_STATE.lock() {
            *guard = None;
        }
    }

    pub fn post_quit_to_thread(thread_id: u32) {
        unsafe {
            let _ = PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }

    unsafe extern "system" fn keyboard_ll_proc(
        code: i32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if code >= 0 && lparam.0 != 0 {
            let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            let is_injected = (kb.flags.0 & LLKHF_INJECTED.0) != 0;
            if !is_injected && kb.vkCode == u32::from(VK_ESCAPE.0) {
                let msg = wparam.0 as u32;
                let is_down_opt = match msg {
                    WM_KEYDOWN | WM_SYSKEYDOWN => Some(true),
                    WM_KEYUP | WM_SYSKEYUP => Some(false),
                    _ => None,
                };
                if let Some(is_down) = is_down_opt {
                    let fire_cb = if let Ok(mut guard) = ACTIVE_HOOK_STATE.lock() {
                        if let Some(st) = guard.as_mut() {
                            if !st.triggered
                                && !st.stop_flag.load(Ordering::Acquire)
                                && st.detector.on_esc_state(is_down, Instant::now())
                            {
                                st.triggered = true;
                                Some(Arc::clone(&st.on_trigger))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(cb) = fire_cb {
                        cb();
                    }
                }
            }
        }
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    pub fn run_monitor_thread(
        stop_flag: Arc<AtomicBool>,
        thread_id_slot: Arc<AtomicU32>,
        on_trigger: Arc<dyn Fn() + Send + Sync>,
    ) {
        let tid = unsafe { GetCurrentThreadId() };
        thread_id_slot.store(tid, Ordering::Release);

        if stop_flag.load(Ordering::Acquire) {
            return;
        }

        if let Ok(mut guard) = ACTIVE_HOOK_STATE.lock() {
            *guard = Some(HookState {
                detector: DoubleEscDetector::new(DEFAULT_DOUBLE_ESC_WINDOW),
                triggered: false,
                stop_flag: Arc::clone(&stop_flag),
                on_trigger: Arc::clone(&on_trigger),
            });
        }

        if let Ok(hook) =
            unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_ll_proc), None, 0) }
        {
            if stop_flag.load(Ordering::Acquire) {
                clear_hook_state();
                unsafe {
                    let _ = UnhookWindowsHookEx(hook);
                }
                return;
            }
            let mut msg = MSG::default();
            while !stop_flag.load(Ordering::Acquire) {
                let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                if ret.0 <= 0 {
                    break;
                }
            }
            clear_hook_state();
            unsafe {
                let _ = UnhookWindowsHookEx(hook);
            }
            return;
        }

        // Fallback when WH_KEYBOARD_LL cannot be installed (e.g. non-interactive desktop):
        // lightweight session-scoped 10ms edge poller that exits immediately on stop_flag.
        clear_hook_state();
        let mut detector = DoubleEscDetector::new(DEFAULT_DOUBLE_ESC_WINDOW);
        while !stop_flag.load(Ordering::Acquire) {
            let state = unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) };
            let is_down = (state as u16 & 0x8000) != 0;
            if detector.on_esc_state(is_down, Instant::now()) {
                on_trigger();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_esc_triggers_within_window_and_ignores_key_repeat() {
        let mut det = DoubleEscDetector::new(Duration::from_millis(450));
        let t0 = Instant::now();

        // First press + OS auto-repeats while held -> must NOT trigger
        assert!(!det.on_esc_state(true, t0));
        assert!(!det.on_esc_state(true, t0 + Duration::from_millis(40)));
        assert!(!det.on_esc_state(true, t0 + Duration::from_millis(80)));
        assert!(!det.on_esc_state(false, t0 + Duration::from_millis(100)));

        // Second press within 450ms of first press -> MUST trigger
        assert!(det.on_esc_state(true, t0 + Duration::from_millis(280)));
        assert!(!det.on_esc_state(false, t0 + Duration::from_millis(310)));

        // Immediate third press starts a fresh window (no duplicate fire)
        assert!(!det.on_esc_state(true, t0 + Duration::from_millis(360)));
    }

    #[test]
    fn double_esc_expires_after_window_boundary() {
        let mut det = DoubleEscDetector::new(Duration::from_millis(450));
        let t0 = Instant::now();

        assert!(!det.on_esc_state(true, t0));
        assert!(!det.on_esc_state(false, t0 + Duration::from_millis(50)));

        // 451ms later -> outside 450ms window, starts a new first press
        assert!(!det.on_esc_state(true, t0 + Duration::from_millis(451)));
        assert!(!det.on_esc_state(false, t0 + Duration::from_millis(500)));

        // Exact 450ms boundary from the 451ms press -> MUST trigger
        assert!(det.on_esc_state(true, t0 + Duration::from_millis(901)));
    }

    #[test]
    fn double_esc_reset_clears_pending_press() {
        let mut det = DoubleEscDetector::default();
        let t0 = Instant::now();

        assert!(!det.on_esc_press(t0));
        det.reset();
        assert!(!det.on_esc_press(t0 + Duration::from_millis(120)));
        assert!(det.on_esc_press(t0 + Duration::from_millis(250)));
    }
}
