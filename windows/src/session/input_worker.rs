//! Session input routing helpers: normalized/screen pixel coordinate transforms, non-drag click
//! classification, focus-borrow suppression state, Winlogon unlock typing thread isolation, and
//! high-rate binary `FastInputPacket` (`0x05`) task runner.

use super::HostPlatform;
use crate::input::{apply_clamped_delta_in_monitor, is_point_in_monitor};
use crate::lock_screen::is_sas_key_chord;
use crate::windows_mgr::interaction::FocusDecision;
use anyhow::Result;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;
use vela_protocol::{ControlMessage, InputEvent, MouseButton};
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

/// Per-session input state tracking focus-borrow suppression, left-button non-drag click bounds,
/// and Winlogon unlock typing isolation.
pub(crate) struct SessionInputState {
    session_start: Instant,
    last_lock_wake_ms: Arc<AtomicU64>,
    unlock_typing_active: Arc<AtomicBool>,
    left_down_px: Option<(i32, i32)>,
    suppressed_button_mask: u8,
    suppressed_keycodes: HashSet<u16>,
    active_keycodes: HashSet<u16>,
}

impl SessionInputState {
    pub(crate) fn new(session_start: Instant) -> Self {
        Self {
            session_start,
            last_lock_wake_ms: Arc::new(AtomicU64::new(0)),
            unlock_typing_active: Arc::new(AtomicBool::new(false)),
            left_down_px: None,
            suppressed_button_mask: 0,
            suppressed_keycodes: HashSet::new(),
            active_keycodes: HashSet::new(),
        }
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
                let is_locked = is_locked_flag.load(Ordering::Relaxed);
                let sas = is_sas_key_chord(mac_keycode, modifiers);
                if !is_locked && !sas {
                    if down {
                        if platform.check_focus_click(false) == FocusDecision::RequireBorrow {
                            if self.suppressed_keycodes.insert(mac_keycode) {
                                session
                                    .send_control(&ControlMessage::FocusRequiredNotice {
                                        reason: "Windows 物理键鼠活跃中，点此临时借用焦点".into(),
                                        x_norm: -1.0,
                                        y_norm: -1.0,
                                    })
                                    .await?;
                            }
                            return Ok(false);
                        }
                        self.suppressed_keycodes.remove(&mac_keycode);
                        self.active_keycodes.insert(mac_keycode);
                    } else {
                        if self.suppressed_keycodes.remove(&mac_keycode) {
                            return Ok(false);
                        }
                        let was_active = self.active_keycodes.remove(&mac_keycode);
                        if !was_active
                            && platform.check_focus_click(false) == FocusDecision::RequireBorrow
                        {
                            return Ok(false);
                        }
                    }
                }
                let now_ms = elapsed_ms(self.session_start).max(1);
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
                if down && !sas && !is_locked {
                    trigger_auto_follow = true;
                }
            }
            InputEvent::TextCommit {
                text,
                bracketed_paste_if_multiline,
            } => {
                if is_locked_flag.load(Ordering::Relaxed) {
                    let now_ms = elapsed_ms(self.session_start).max(1);
                    last_remote_input_ms.store(now_ms, Ordering::Relaxed);
                    if !text.is_empty() && !self.unlock_typing_active.swap(true, Ordering::SeqCst) {
                        let prev_wake = self.last_lock_wake_ms.load(Ordering::Relaxed);
                        let need_wake = should_wake_lock_curtain(prev_wake, now_ms);
                        self.last_lock_wake_ms.store(now_ms, Ordering::Relaxed);
                        let plat_u = Arc::clone(platform);
                        let typing_flag = Arc::clone(&self.unlock_typing_active);
                        let wake_ref = Arc::clone(&self.last_lock_wake_ms);
                        let start = self.session_start;
                        // Run Winlogon unlock typing on a dedicated short-lived OS thread
                        // (never Tokio's blocking pool) so SetThreadDesktop stays isolated.
                        if std::thread::Builder::new()
                            .name("vela-win-unlock".to_string())
                            .spawn(move || {
                                let _reset_guard = ResetAtomicBoolOnDrop(typing_flag);
                                plat_u.inject_winlogon_unlock_text(&text, need_wake, true);
                                wake_ref.store(elapsed_ms(start).max(1), Ordering::Relaxed);
                            })
                            .is_err()
                        {
                            self.unlock_typing_active.store(false, Ordering::SeqCst);
                        }
                    }
                } else {
                    if text.is_empty() {
                        return Ok(false);
                    }
                    if platform.check_focus_click(false) == FocusDecision::RequireBorrow {
                        session
                            .send_control(&ControlMessage::FocusRequiredNotice {
                                reason:
                                    "Windows 物理键鼠活跃中，远端文字已保留在草稿，未写入本机窗口"
                                        .into(),
                                x_norm: -1.0,
                                y_norm: -1.0,
                            })
                            .await?;
                        return Ok(false);
                    }
                    let now_ms = elapsed_ms(self.session_start).max(1);
                    last_remote_input_ms.store(now_ms, Ordering::Relaxed);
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

/// Spawns the dedicated binary `FastInputPacket` (`0x05`) receiver task for one `VelaSession`.
/// Suppresses cursor/pointer injection while Windows is locked (`WinSta0\Winlogon`) or while local
/// physical HID is actively protected (`FocusDecision::RequireBorrow`) so remote touch/mouse moves
/// never hijack the physical Windows user's cursor.
pub(crate) fn spawn_fast_input_task(
    session: Arc<VelaSession>,
    platform: Arc<dyn HostPlatform>,
    session_start: Instant,
    is_locked_flag: Arc<AtomicBool>,
    last_remote_input_ms: Arc<AtomicU64>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Ok(pkt) = session.recv_fast_input().await {
            if is_locked_flag.load(Ordering::Relaxed) {
                continue;
            }
            if platform.check_focus_click(false) == FocusDecision::RequireBorrow {
                continue;
            }
            last_remote_input_ms.store(elapsed_ms(session_start).max(1), Ordering::Relaxed);
            platform.record_remote_input();
            platform.inject_fast_input(&pkt);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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

    struct StubInputPlatform {
        require_borrow: AtomicBool,
        record_remote_calls: AtomicU64,
        injected: std::sync::Mutex<Vec<InputEvent>>,
        unlock_texts: std::sync::Mutex<Vec<(String, bool, bool)>>,
    }

    impl StubInputPlatform {
        fn new(require_borrow: bool) -> Self {
            Self {
                require_borrow: AtomicBool::new(require_borrow),
                record_remote_calls: AtomicU64::new(0),
                injected: std::sync::Mutex::new(Vec::new()),
                unlock_texts: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl HostPlatform for StubInputPlatform {
        fn host_name(&self) -> String {
            "stub-win".into()
        }
        fn p2p_endpoint_id(&self) -> String {
            String::new()
        }
        fn downloads_dir(&self) -> std::path::PathBuf {
            std::env::temp_dir()
        }
        fn display_status(&self) -> crate::display::DisplayModeStatus {
            crate::display::select_active_display(&[], false).0
        }
        fn clipboard_sync_enabled(&self) -> bool {
            false
        }
        fn inject_input(&self, event: &InputEvent) {
            self.injected.lock().unwrap().push(event.clone());
        }
        fn inject_winlogon_unlock_text(
            &self,
            text: &str,
            wake_curtain_first: bool,
            press_enter: bool,
        ) {
            self.unlock_texts.lock().unwrap().push((
                text.to_string(),
                wake_curtain_first,
                press_enter,
            ));
        }
        fn inject_fast_input(&self, _pkt: &vela_protocol::FastInputPacket) {}
        fn switch_space(&self, _direction: i8) {}
        fn pinch_zoom(&self, _scale_delta: f32, _x_norm: f32, _y_norm: f32) {}
        fn list_windows(&self) -> Vec<vela_protocol::WindowInfo> {
            Vec::new()
        }
        fn pull_window(&self, _window_id: u32) {}
        fn return_window(&self, _window_id: u32) {}
        fn return_all_windows(&self) {}
        fn focus_window(&self, _window_id: u32) {}
        fn set_clipboard_text(&self, _text: &str) {}
        fn set_clipboard_image(&self, _mime: &str, _bytes: &[u8]) {}
        fn record_remote_input(&self) {
            self.record_remote_calls.fetch_add(1, Ordering::SeqCst);
        }
        fn check_focus_click(&self, force_borrow: bool) -> FocusDecision {
            if !force_borrow && self.require_borrow.load(Ordering::SeqCst) {
                FocusDecision::RequireBorrow
            } else {
                FocusDecision::Allow
            }
        }
    }

    #[tokio::test]
    async fn gates_unlocked_text_commit_and_keys_on_hid_while_preserving_winlogon_unlock() {
        let server = Arc::new(
            vela_transport::VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap(),
        );
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let srv_accept = Arc::clone(&server);
        let accept_task = tokio::spawn(async move { srv_accept.accept().await.unwrap() });
        let (client, _, _) =
            vela_transport::connect_race(&[addr], Some(&fp), std::time::Duration::from_secs(3))
                .await
                .unwrap();
        // Open the QUIC control bi-stream by sending an initial Ping so server.accept() completes.
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        let server_session = Arc::new(accept_task.await.unwrap());
        assert!(matches!(
            server_session.recv_control().await.unwrap(),
            ControlMessage::Ping { ts_us: 1 }
        ));

        let platform = Arc::new(StubInputPlatform::new(true));
        let platform_dyn: Arc<dyn HostPlatform> = platform.clone();
        let is_locked = AtomicBool::new(false);
        let last_remote_ms = AtomicU64::new(0);
        let mut state = SessionInputState::new(Instant::now());

        // 1. Unlocked TextCommit while Windows physical HID is active -> blocked + FocusRequiredNotice
        let follow = state
            .handle_input_event(
                InputEvent::TextCommit {
                    text: "rm -rf /tmp/demo\nls".into(),
                    bracketed_paste_if_multiline: true,
                },
                &server_session,
                &platform_dyn,
                &is_locked,
                &last_remote_ms,
            )
            .await
            .unwrap();
        assert!(!follow);
        assert!(platform.injected.lock().unwrap().is_empty());
        assert_eq!(platform.record_remote_calls.load(Ordering::SeqCst), 0);
        assert_eq!(last_remote_ms.load(Ordering::SeqCst), 0);
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::FocusRequiredNotice { x_norm, y_norm, .. }
                if (x_norm + 1.0).abs() < 1e-4 && (y_norm + 1.0).abs() < 1e-4
        ));

        // 2. Unlocked Key down + up while HID active -> blocked + single FocusRequiredNotice
        assert!(
            !state
                .handle_input_event(
                    InputEvent::Key {
                        mac_keycode: 0,
                        modifiers: 0,
                        down: true,
                    },
                    &server_session,
                    &platform_dyn,
                    &is_locked,
                    &last_remote_ms,
                )
                .await
                .unwrap()
        );
        assert!(
            !state
                .handle_input_event(
                    InputEvent::Key {
                        mac_keycode: 0,
                        modifiers: 0,
                        down: false,
                    },
                    &server_session,
                    &platform_dyn,
                    &is_locked,
                    &last_remote_ms,
                )
                .await
                .unwrap()
        );
        assert!(platform.injected.lock().unwrap().is_empty());
        assert_eq!(platform.record_remote_calls.load(Ordering::SeqCst), 0);
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::FocusRequiredNotice { x_norm, y_norm, .. }
                if (x_norm + 1.0).abs() < 1e-4 && (y_norm + 1.0).abs() < 1e-4
        ));

        // 3. When HID goes idle (Allow), TextCommit injects and records remote input cleanly
        platform.require_borrow.store(false, Ordering::SeqCst);
        let _ = state
            .handle_input_event(
                InputEvent::TextCommit {
                    text: "你好世界".into(),
                    bracketed_paste_if_multiline: true,
                },
                &server_session,
                &platform_dyn,
                &is_locked,
                &last_remote_ms,
            )
            .await
            .unwrap();
        assert_eq!(platform.injected.lock().unwrap().len(), 1);
        assert_eq!(platform.record_remote_calls.load(Ordering::SeqCst), 1);
        assert!(last_remote_ms.load(Ordering::SeqCst) > 0);

        // 4. Key pressed while Allow still releases on key-up even if HID becomes active mid-press
        assert!(
            state
                .handle_input_event(
                    InputEvent::Key {
                        mac_keycode: 1,
                        modifiers: 0,
                        down: true,
                    },
                    &server_session,
                    &platform_dyn,
                    &is_locked,
                    &last_remote_ms,
                )
                .await
                .unwrap()
        );
        platform.require_borrow.store(true, Ordering::SeqCst);
        let _ = state
            .handle_input_event(
                InputEvent::Key {
                    mac_keycode: 1,
                    modifiers: 0,
                    down: false,
                },
                &server_session,
                &platform_dyn,
                &is_locked,
                &last_remote_ms,
            )
            .await
            .unwrap();
        assert_eq!(platform.injected.lock().unwrap().len(), 3);

        // 5. Locked Winlogon desktop TextCommit bypasses RequireBorrow and unlocks cleanly
        is_locked.store(true, Ordering::SeqCst);
        let _ = state
            .handle_input_event(
                InputEvent::TextCommit {
                    text: "998877".into(),
                    bracketed_paste_if_multiline: false,
                },
                &server_session,
                &platform_dyn,
                &is_locked,
                &last_remote_ms,
            )
            .await
            .unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(1);
        while Instant::now() < deadline {
            if !platform.unlock_texts.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            *platform.unlock_texts.lock().unwrap(),
            vec![("998877".to_string(), true, true)]
        );

        server.close();
    }
}
