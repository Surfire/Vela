//! Session input routing helpers: normalized/screen pixel coordinate transforms, non-drag click
//! classification, focus-borrow suppression state, Winlogon unlock typing thread isolation, and
//! high-rate binary `FastInputPacket` (`0x05`) task runner.

use super::HostPlatform;
use crate::input::{
    STYLUS_FLAG_CONTACT, STYLUS_FLAG_HOVER, apply_clamped_delta_in_monitor, is_point_in_monitor,
};
use crate::lock_screen::is_sas_key_chord;
use crate::windows_mgr::interaction::FocusDecision;
use anyhow::Result;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use vela_protocol::{ControlMessage, FastInputOp, FastInputPacket, InputEvent, MouseButton};
use vela_transport::VelaSession;

pub use crate::input::Win32InputWorker;

/// Maximum pointer travel distance (pixels) between left button down & up to qualify as a non-drag click.
pub const MAX_CLICK_DRAG_DISTANCE_PX: i64 = 8;
/// Cooldown (ms) after SAS / lock wake within which the Winlogon curtain is already dismissed.
pub const LOCK_WAKE_COOLDOWN_MS: u64 = 3_500;
/// Window (ms) after remote input during which newly opened physical-monitor windows auto-follow.
pub const AUTO_FOLLOW_REMOTE_WINDOW_MS: u64 = 4_000;

pub(crate) const MAC_KEYCODE_RETURN: u16 = 36;
pub(crate) const MAC_KEYCODE_KP_ENTER: u16 = 76;

/// Maps normalized `[0.0, 1.0]` pointer coordinates into desktop pixel coordinates inside `bounds`
/// `(left, top, width, height)`.
pub fn norm_to_screen_px(x_norm: f32, y_norm: f32, bounds: (i32, i32, i32, i32)) -> (i32, i32) {
    let (left, top, width, height) = bounds;
    let sx =
        left + ((f64::from(x_norm.clamp(0.0, 1.0)) * f64::from((width - 1).max(0))).round() as i32);
    let sy =
        top + ((f64::from(y_norm.clamp(0.0, 1.0)) * f64::from((height - 1).max(0))).round() as i32);
    (sx, sy)
}

/// Converts desktop pixel coordinates `(sx, sy)` into normalized `[0.0, 1.0]` coordinates inside `bounds`.
pub fn screen_px_to_norm(sx: i32, sy: i32, bounds: (i32, i32, i32, i32)) -> (f32, f32) {
    let (left, top, width, height) = bounds;
    let xn = if width > 1 {
        ((sx - left) as f32 / (width - 1) as f32).clamp(0.0, 1.0)
    } else {
        0.5
    };
    let yn = if height > 1 {
        ((sy - top) as f32 / (height - 1) as f32).clamp(0.0, 1.0)
    } else {
        0.5
    };
    (xn, yn)
}

/// Returns `true` when pointer movement between button down & up is `<= 8px` (non-drag click).
pub fn is_non_drag_click(down_px: (i32, i32), up_px: (i32, i32)) -> bool {
    let dx = i64::from(up_px.0) - i64::from(down_px.0);
    let dy = i64::from(up_px.1) - i64::from(down_px.1);
    dx * dx + dy * dy <= MAX_CLICK_DRAG_DISTANCE_PX * MAX_CLICK_DRAG_DISTANCE_PX
}

/// Returns `true` when the Winlogon wallpaper curtain should be woken before typing unlock text.
pub fn should_wake_lock_curtain(last_wake_ms: u64, now_ms: u64) -> bool {
    last_wake_ms == 0 || now_ms.saturating_sub(last_wake_ms) > LOCK_WAKE_COOLDOWN_MS
}

/// Returns `true` when remote input occurred within `AUTO_FOLLOW_REMOTE_WINDOW_MS` (`< 4000ms`).
pub fn is_remote_input_recent(last_input_ms: u64, now_ms: u64) -> bool {
    last_input_ms != 0 && now_ms.saturating_sub(last_input_ms) < AUTO_FOLLOW_REMOTE_WINDOW_MS
}

#[inline]
pub(crate) fn elapsed_ms(start: Instant) -> u64 {
    start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
}

fn mouse_button_bit(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1 << 0,
        MouseButton::Right => 1 << 1,
        MouseButton::Middle => 1 << 2,
    }
}

struct ResetAtomicBoolOnDrop(Arc<AtomicBool>);

impl Drop for ResetAtomicBoolOnDrop {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct UnlockCancellerState {
    session_ended: bool,
    active_token: Option<Arc<AtomicBool>>,
}

/// Coordinates per-attempt Winlogon unlock typing cancellation bound to BOTH session liveness
/// (`end_session`) and OS lock state (`cancel_active` on `locked -> unlocked`).
#[derive(Clone, Default)]
pub(crate) struct UnlockCanceller {
    inner: Arc<Mutex<UnlockCancellerState>>,
}

impl UnlockCanceller {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn begin_attempt(&self) -> Option<Arc<AtomicBool>> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.session_ended {
            return None;
        }
        if let Some(prev) = g.active_token.take() {
            prev.store(true, Ordering::SeqCst);
        }
        let token = Arc::new(AtomicBool::new(false));
        g.active_token = Some(Arc::clone(&token));
        Some(token)
    }

    pub(crate) fn cancel_active(&self) {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref token) = g.active_token {
            token.store(true, Ordering::SeqCst);
        }
    }

    pub(crate) fn end_session(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.session_ended = true;
        if let Some(token) = g.active_token.take() {
            token.store(true, Ordering::SeqCst);
        }
    }
}

/// Per-session input state tracking focus-borrow suppression, left-button non-drag click bounds,
/// and Winlogon unlock typing isolation & cancellation.
pub(crate) struct SessionInputState {
    session_start: Instant,
    last_lock_wake_ms: Arc<AtomicU64>,
    unlock_typing_active: Arc<AtomicBool>,
    unlock_canceller: UnlockCanceller,
    left_down_px: Option<(i32, i32)>,
    suppressed_button_mask: u8,
}

impl SessionInputState {
    pub(crate) fn new(session_start: Instant) -> Self {
        Self {
            session_start,
            last_lock_wake_ms: Arc::new(AtomicU64::new(0)),
            unlock_typing_active: Arc::new(AtomicBool::new(false)),
            unlock_canceller: UnlockCanceller::new(),
            left_down_px: None,
            suppressed_button_mask: 0,
        }
    }

    pub(crate) fn unlock_canceller(&self) -> UnlockCanceller {
        self.unlock_canceller.clone()
    }

    pub(crate) fn cancel_session_unlock(&self) {
        self.unlock_canceller.end_session();
    }

    /// Handles one `ControlMessage::Input(event)` and returns `true` when auto-follow should be
    /// nudged after a short input debounce.
    pub(crate) async fn handle_input_event(
        &mut self,
        event: InputEvent,
        session: &Arc<VelaSession>,
        platform: &Arc<dyn HostPlatform>,
        is_locked_flag: &AtomicBool,
        last_remote_input_ms: &AtomicU64,
    ) -> Result<bool> {
        let mut trigger_auto_follow = false;
        match event {
            InputEvent::PointerButton {
                x_norm,
                y_norm,
                button,
                down: true,
                use_current_pos,
            } => {
                let bounds = platform.target_monitor_bounds();
                if platform.check_focus_click(false) == FocusDecision::RequireBorrow {
                    self.suppressed_button_mask |= mouse_button_bit(button);
                    if button == MouseButton::Left {
                        self.left_down_px = None;
                    }
                    let (notice_x, notice_y) = if use_current_pos {
                        platform
                            .current_cursor_screen_pos()
                            .map(|(sx, sy)| screen_px_to_norm(sx, sy, bounds))
                            .unwrap_or((x_norm, y_norm))
                    } else {
                        (x_norm, y_norm)
                    };
                    session
                        .send_control(&ControlMessage::FocusRequiredNotice {
                            reason: "Windows 物理键鼠活跃中，点此临时借用焦点".into(),
                            x_norm: notice_x,
                            y_norm: notice_y,
                        })
                        .await?;
                } else {
                    self.suppressed_button_mask &= !mouse_button_bit(button);
                    if button == MouseButton::Left {
                        let down_px = if use_current_pos {
                            match platform.current_cursor_screen_pos() {
                                Some(pos) if is_point_in_monitor(pos, bounds) => pos,
                                Some(_) => apply_clamped_delta_in_monitor(None, 0.0, 0.0, bounds),
                                None => norm_to_screen_px(x_norm, y_norm, bounds),
                            }
                        } else {
                            norm_to_screen_px(x_norm, y_norm, bounds)
                        };
                        self.left_down_px = Some(down_px);
                    }
                    last_remote_input_ms
                        .store(elapsed_ms(self.session_start).max(1), Ordering::Relaxed);
                    platform.record_remote_input();
                    platform.inject_input(&InputEvent::PointerButton {
                        x_norm,
                        y_norm,
                        button,
                        down: true,
                        use_current_pos,
                    });
                }
            }
            InputEvent::PointerButton {
                x_norm,
                y_norm,
                button,
                down: false,
                use_current_pos,
            } => {
                let bit = mouse_button_bit(button);
                if (self.suppressed_button_mask & bit) != 0 {
                    self.suppressed_button_mask &= !bit;
                    if button == MouseButton::Left {
                        self.left_down_px = None;
                    }
                } else {
                    last_remote_input_ms
                        .store(elapsed_ms(self.session_start).max(1), Ordering::Relaxed);
                    platform.record_remote_input();
                    platform.inject_input(&InputEvent::PointerButton {
                        x_norm,
                        y_norm,
                        button,
                        down: false,
                        use_current_pos,
                    });
                    let mut allow_auto_follow = true;
                    if button == MouseButton::Left
                        && let Some(down_px) = self.left_down_px.take()
                    {
                        let bounds = platform.target_monitor_bounds();
                        let up_px = if use_current_pos {
                            match platform.current_cursor_screen_pos() {
                                Some(pos) if is_point_in_monitor(pos, bounds) => pos,
                                Some(_) => apply_clamped_delta_in_monitor(None, 0.0, 0.0, bounds),
                                None => norm_to_screen_px(x_norm, y_norm, bounds),
                            }
                        } else {
                            norm_to_screen_px(x_norm, y_norm, bounds)
                        };
                        if is_non_drag_click(down_px, up_px) {
                            platform.probe_editable_focus_after_click(up_px.0, up_px.1, bounds);
                        } else {
                            // Drag gestures (e.g. intentionally dragging a window onto the physical
                            // monitor) must not trigger auto-follow pull-back.
                            allow_auto_follow = false;
                        }
                    }
                    if allow_auto_follow && !is_locked_flag.load(Ordering::Relaxed) {
                        trigger_auto_follow = true;
                    }
                }
            }
            InputEvent::ConfirmFocusBorrow {
                x_norm,
                y_norm,
                button,
            } => {
                self.suppressed_button_mask &= !mouse_button_bit(button);
                self.left_down_px = None;
                last_remote_input_ms
                    .store(elapsed_ms(self.session_start).max(1), Ordering::Relaxed);
                platform.confirm_focus_borrow();
                platform.record_remote_input();
                platform.inject_input(&InputEvent::ConfirmFocusBorrow {
                    x_norm,
                    y_norm,
                    button,
                });
                if button == MouseButton::Left {
                    let bounds = platform.target_monitor_bounds();
                    let (sx, sy) = norm_to_screen_px(x_norm, y_norm, bounds);
                    platform.probe_editable_focus_after_click(sx, sy, bounds);
                }
                if !is_locked_flag.load(Ordering::Relaxed) {
                    trigger_auto_follow = true;
                }
            }
            InputEvent::SemanticTap { x_norm, y_norm } => {
                if platform.check_focus_click(false) == FocusDecision::RequireBorrow {
                    session
                        .send_control(&ControlMessage::FocusRequiredNotice {
                            reason: "Windows 物理键鼠活跃中，点此临时借用焦点".into(),
                            x_norm,
                            y_norm,
                        })
                        .await?;
                } else {
                    last_remote_input_ms
                        .store(elapsed_ms(self.session_start).max(1), Ordering::Relaxed);
                    platform.record_remote_input();
                    platform.inject_input(&InputEvent::SemanticTap { x_norm, y_norm });
                    let bounds = platform.target_monitor_bounds();
                    let (sx, sy) = norm_to_screen_px(x_norm, y_norm, bounds);
                    platform.probe_editable_focus_after_click(sx, sy, bounds);
                    if !is_locked_flag.load(Ordering::Relaxed) {
                        trigger_auto_follow = true;
                    }
                }
            }
            InputEvent::Key {
                mac_keycode,
                modifiers,
                down,
            } => {
                if self.unlock_typing_active.load(Ordering::Relaxed)
                    && modifiers == 0
                    && matches!(mac_keycode, MAC_KEYCODE_RETURN | MAC_KEYCODE_KP_ENTER)
                {
                    return Ok(false);
                }
                let now_ms = elapsed_ms(self.session_start).max(1);
                let sas = is_sas_key_chord(mac_keycode, modifiers);
                if sas && down {
                    self.last_lock_wake_ms.store(now_ms, Ordering::Relaxed);
                }
                last_remote_input_ms.store(now_ms, Ordering::Relaxed);
                platform.record_remote_input();
                platform.inject_input(&InputEvent::Key {
                    mac_keycode,
                    modifiers,
                    down,
                });
                if down && !sas && !is_locked_flag.load(Ordering::Relaxed) {
                    trigger_auto_follow = true;
                }
            }
            InputEvent::TextCommit {
                text,
                bracketed_paste_if_multiline,
            } => {
                let now_ms = elapsed_ms(self.session_start).max(1);
                last_remote_input_ms.store(now_ms, Ordering::Relaxed);
                if is_locked_flag.load(Ordering::SeqCst) {
                    if !text.is_empty() && !self.unlock_typing_active.swap(true, Ordering::SeqCst) {
                        let Some(cancel_token) = self.unlock_canceller.begin_attempt() else {
                            self.unlock_typing_active.store(false, Ordering::SeqCst);
                            return Ok(false);
                        };
                        let prev_wake = self.last_lock_wake_ms.load(Ordering::Relaxed);
                        let need_wake = should_wake_lock_curtain(prev_wake, now_ms);
                        self.last_lock_wake_ms.store(now_ms, Ordering::Relaxed);
                        let plat_u = Arc::clone(platform);
                        let typing_flag = Arc::clone(&self.unlock_typing_active);
                        let wake_ref = Arc::clone(&self.last_lock_wake_ms);
                        let start = self.session_start;
                        // Run Winlogon unlock typing on a dedicated short-lived OS thread
                        // (never Tokio's blocking pool) so SetThreadDesktop stays isolated,
                        // bound to `cancel_token` for instant abort on unlock or disconnect.
                        if std::thread::Builder::new()
                            .name("vela-win-unlock".to_string())
                            .spawn(move || {
                                let _reset_guard = ResetAtomicBoolOnDrop(typing_flag);
                                plat_u.inject_winlogon_unlock_text(
                                    &text,
                                    need_wake,
                                    true,
                                    cancel_token,
                                );
                                wake_ref.store(elapsed_ms(start).max(1), Ordering::Relaxed);
                            })
                            .is_err()
                        {
                            self.unlock_typing_active.store(false, Ordering::SeqCst);
                        }
                    }
                } else {
                    platform.record_remote_input();
                    platform.inject_input(&InputEvent::TextCommit {
                        text,
                        bracketed_paste_if_multiline,
                    });
                }
            }
            other => {
                last_remote_input_ms
                    .store(elapsed_ms(self.session_start).max(1), Ordering::Relaxed);
                platform.record_remote_input();
                platform.inject_input(&other);
            }
        }
        Ok(trigger_auto_follow)
    }
}

impl Drop for SessionInputState {
    fn drop(&mut self) {
        self.unlock_canceller.end_session();
    }
}

/// Tracks active stylus contact/range across `FastInputPacket` (`0x05`) delivery so pen lift
/// (`!CONTACT`) and range exit (`!HOVER && !CONTACT`) transitions are ALWAYS forwarded even if
/// local physical HID triggers `FocusDecision::RequireBorrow` mid-stroke.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FastInputStylusGate {
    pen_in_contact: bool,
    pen_in_range: bool,
}

impl FastInputStylusGate {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn should_forward(
        &mut self,
        pkt: &FastInputPacket,
        is_locked: bool,
        focus_decision: FocusDecision,
    ) -> bool {
        if is_locked {
            self.pen_in_contact = false;
            self.pen_in_range = false;
            return false;
        }
        if matches!(pkt.op_kind(), Ok(FastInputOp::Stylus)) {
            let pkt_contact = (pkt.flags & STYLUS_FLAG_CONTACT) != 0;
            let pkt_range = pkt_contact || (pkt.flags & STYLUS_FLAG_HOVER) != 0;
            if focus_decision == FocusDecision::RequireBorrow {
                let is_lift = self.pen_in_contact && !pkt_contact;
                let is_exit = self.pen_in_range && !pkt_range;
                if is_lift || is_exit {
                    self.pen_in_contact = pkt_contact;
                    self.pen_in_range = pkt_range;
                    return true;
                }
                return false;
            }
            self.pen_in_contact = pkt_contact;
            self.pen_in_range = pkt_range;
            return true;
        }
        focus_decision != FocusDecision::RequireBorrow
    }
}

/// Spawns the dedicated binary `FastInputPacket` (`0x05`) receiver task for one `VelaSession`.
/// Suppresses cursor/pointer injection while Windows is locked (`WinSta0\Winlogon`) or while local
/// physical HID is actively protected (`FocusDecision::RequireBorrow`), EXCEPT stylus lift/exit
/// packets whenever pen contact or hover range is currently active so strokes never stick down.
pub(crate) fn spawn_fast_input_task(
    session: Arc<VelaSession>,
    platform: Arc<dyn HostPlatform>,
    session_start: Instant,
    is_locked_flag: Arc<AtomicBool>,
    last_remote_input_ms: Arc<AtomicU64>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut stylus_gate = FastInputStylusGate::new();
        while let Ok(pkt) = session.recv_fast_input().await {
            let locked = is_locked_flag.load(Ordering::Relaxed);
            let decision = if locked {
                FocusDecision::Allow
            } else {
                platform.check_focus_click(false)
            };
            if !stylus_gate.should_forward(&pkt, locked, decision) {
                continue;
            }
            if decision != FocusDecision::RequireBorrow {
                last_remote_input_ms.store(elapsed_ms(session_start).max(1), Ordering::Relaxed);
            }
            platform.record_remote_input();
            platform.inject_fast_input(&pkt);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::DisplayModeStatus;
    use std::path::PathBuf;
    use std::time::Duration;
    use vela_protocol::WindowInfo;
    use vela_transport::{VelaServer, connect_race};

    struct StylusGateMockPlatform {
        require_borrow: AtomicBool,
        fast_inputs: Mutex<Vec<FastInputPacket>>,
    }

    impl HostPlatform for StylusGateMockPlatform {
        fn host_name(&self) -> String {
            "TestHost".into()
        }
        fn p2p_endpoint_id(&self) -> String {
            String::new()
        }
        fn downloads_dir(&self) -> PathBuf {
            PathBuf::new()
        }
        fn display_status(&self) -> DisplayModeStatus {
            DisplayModeStatus::default()
        }
        fn clipboard_sync_enabled(&self) -> bool {
            false
        }
        fn inject_input(&self, _event: &InputEvent) {}
        fn inject_fast_input(&self, pkt: &FastInputPacket) {
            self.fast_inputs.lock().unwrap().push(*pkt);
        }
        fn switch_space(&self, _direction: i8) {}
        fn pinch_zoom(&self, _scale_delta: f32, _x_norm: f32, _y_norm: f32) {}
        fn list_windows(&self) -> Vec<WindowInfo> {
            Vec::new()
        }
        fn pull_window(&self, _window_id: u32) {}
        fn return_window(&self, _window_id: u32) {}
        fn return_all_windows(&self) {}
        fn focus_window(&self, _window_id: u32) {}
        fn set_clipboard_text(&self, _text: &str) {}
        fn set_clipboard_image(&self, _mime: &str, _bytes: &[u8]) {}
        fn check_focus_click(&self, _force_borrow: bool) -> FocusDecision {
            if self.require_borrow.load(Ordering::SeqCst) {
                FocusDecision::RequireBorrow
            } else {
                FocusDecision::Allow
            }
        }
    }

    #[test]
    fn non_drag_click_threshold_enforces_8px_radius() {
        assert!(is_non_drag_click((100, 100), (108, 100)));
        assert!(is_non_drag_click((100, 100), (105, 106)));
        assert!(!is_non_drag_click((100, 100), (109, 100)));
        assert!(!is_non_drag_click((100, 100), (106, 106)));
    }

    #[test]
    fn wake_cooldown_and_remote_input_window_helpers_enforce_bounds() {
        assert!(should_wake_lock_curtain(0, 100));
        assert!(!should_wake_lock_curtain(100, 3_600));
        assert!(should_wake_lock_curtain(100, 3_601));

        assert!(!is_remote_input_recent(0, 500));
        assert!(is_remote_input_recent(100, 4_099));
        assert!(!is_remote_input_recent(100, 4_100));
    }

    #[tokio::test]
    async fn spawn_fast_input_task_forwards_stylus_lift_and_exit_during_require_borrow() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let srv_ref = Arc::clone(&server);
        let accept_task = tokio::spawn(async move { Arc::new(srv_ref.accept().await.unwrap()) });
        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect");
        // Open QUIC bidi control stream-0 on the wire so server `accept_bi()` resolves immediately.
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .expect("open control stream");
        let server_session = accept_task.await.unwrap();

        let platform = Arc::new(StylusGateMockPlatform {
            require_borrow: AtomicBool::new(false),
            fast_inputs: Mutex::new(Vec::new()),
        });
        let locked = Arc::new(AtomicBool::new(false));
        let last_input = Arc::new(AtomicU64::new(0));
        let task = spawn_fast_input_task(
            Arc::clone(&server_session),
            Arc::clone(&platform) as Arc<dyn HostPlatform>,
            Instant::now(),
            Arc::clone(&locked),
            Arc::clone(&last_input),
        );

        let stylus_down = FastInputPacket {
            op: FastInputOp::Stylus as u8,
            flags: STYLUS_FLAG_CONTACT | STYLUS_FLAG_HOVER,
            aux: 0,
            f0: 0.4,
            f1: 0.5,
            f2: 0.8,
            f3: 0.0,
            f4: 0.0,
        };
        client.send_fast_input(stylus_down).await.unwrap();
        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while platform.fast_inputs.lock().unwrap().is_empty() && Instant::now() < wait_deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(platform.fast_inputs.lock().unwrap().len(), 1);

        // Local physical HID wakes up mid-stroke -> FocusDecision::RequireBorrow!
        platform.require_borrow.store(true, Ordering::SeqCst);

        // Ordinary pointer move and continued in-contact drawing must be suppressed...
        let move_pkt = FastInputPacket {
            op: FastInputOp::PointerMove as u8,
            flags: 0,
            aux: 0,
            f0: 0.6,
            f1: 0.6,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        let still_drawing = FastInputPacket {
            flags: STYLUS_FLAG_CONTACT | STYLUS_FLAG_HOVER,
            f0: 0.45,
            ..stylus_down
        };
        // ...while contact lift (HOVER only) and range exit (flags = 0) MUST pass through!
        let stylus_lift = FastInputPacket {
            flags: STYLUS_FLAG_HOVER,
            f0: 0.46,
            f2: 0.0,
            ..stylus_down
        };
        let stylus_exit = FastInputPacket {
            flags: 0,
            f0: 0.47,
            f2: 0.0,
            ..stylus_down
        };
        // A redundant post-exit idle packet (pen no longer active) must be dropped.
        let post_exit = FastInputPacket {
            flags: 0,
            f0: 0.48,
            f2: 0.0,
            ..stylus_down
        };

        client.send_fast_input(move_pkt).await.unwrap();
        client.send_fast_input(still_drawing).await.unwrap();
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert_eq!(
            platform.fast_inputs.lock().unwrap().len(),
            1,
            "move and in-contact drawing must remain suppressed during RequireBorrow"
        );

        // Send contact lift (HOVER only) and verify it passes through before sending range exit.
        client.send_fast_input(stylus_lift).await.unwrap();
        let wait_lift = Instant::now() + Duration::from_secs(2);
        while platform.fast_inputs.lock().unwrap().len() < 2 && Instant::now() < wait_lift {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(platform.fast_inputs.lock().unwrap().len(), 2);

        // Send range exit (flags = 0) and verify it passes through.
        client.send_fast_input(stylus_exit).await.unwrap();
        let wait_exit = Instant::now() + Duration::from_secs(2);
        while platform.fast_inputs.lock().unwrap().len() < 3 && Instant::now() < wait_exit {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(platform.fast_inputs.lock().unwrap().len(), 3);

        // Now pen is neither in contact nor in range -> redundant post-exit idle packet MUST drop!
        client.send_fast_input(post_exit).await.unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;

        let received = platform.fast_inputs.lock().unwrap().clone();
        assert_eq!(
            received.len(),
            3,
            "expected initial CONTACT + lift(HOVER) + exit(0) only, got {received:?}"
        );
        assert_eq!(received[0].flags, STYLUS_FLAG_CONTACT | STYLUS_FLAG_HOVER);
        assert_eq!(received[1].flags, STYLUS_FLAG_HOVER);
        assert_eq!(received[2].flags, 0);

        task.abort();
        client.close();
        server_session.close();
        server.close();
    }
}
