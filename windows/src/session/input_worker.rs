//! Session input routing helpers: normalized/screen pixel coordinate transforms, non-drag click
//! classification, focus-borrow suppression state, Winlogon unlock typing thread isolation, and
//! high-rate binary `FastInputPacket` (`0x05`) task runner.

use super::HostPlatform;
use crate::input::{
    STYLUS_FLAG_CONTACT, STYLUS_FLAG_HOVER, apply_clamped_delta_in_monitor, is_point_in_monitor,
    record_input_focus_drop,
};
use crate::lock_screen::{DesktopCoordinator, DesktopState, DesktopSwitchPolicy, is_sas_key_chord};
use crate::windows_mgr::interaction::FocusDecision;
use anyhow::Result;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use vela_protocol::{
    ControlMessage, FastInputOp, FastInputPacket, InputEvent, MouseButton,
    POINTER_DELTA_FLAG_CUMULATIVE,
};
use vela_transport::{ClientPermissionTier, HostAuthManager, VelaSession};
use zeroize::Zeroizing;

pub use crate::input::Win32InputWorker;

/// Maximum pointer travel distance (pixels) between left button down & up to qualify as a non-drag click.
pub const MAX_CLICK_DRAG_DISTANCE_PX: i64 = 8;
/// Cooldown (ms) after SAS / lock wake within which the Winlogon curtain is already dismissed.
pub const LOCK_WAKE_COOLDOWN_MS: u64 = 3_500;
/// Window (ms) after remote input during which newly opened physical-monitor windows auto-follow.
pub const AUTO_FOLLOW_REMOTE_WINDOW_MS: u64 = 4_000;

pub(crate) const MAC_KEYCODE_RETURN: u16 = 36;
pub(crate) const MAC_KEYCODE_KP_ENTER: u16 = 76;

/// Maps normalized `[0.0, 1.0]` pointer coordinates into physical desktop pixel coordinates
/// inside `bounds` `(left, top, width, height)` using the unified transform shared with
/// `display_geometry.rs`, `input.rs`, and `cursor.rs`.
pub fn norm_to_screen_px(x_norm: f32, y_norm: f32, bounds: (i32, i32, i32, i32)) -> (i32, i32) {
    crate::display::norm_to_screen_px_rect(
        x_norm,
        y_norm,
        crate::display::DisplayRectPx::from_tuple(bounds),
    )
}

/// Converts physical desktop pixel coordinates `(sx, sy)` into pixel-center normalized
/// `[0.0, 1.0]` coordinates inside `bounds`. Exact inverse of [`norm_to_screen_px`].
pub fn screen_px_to_norm(sx: i32, sy: i32, bounds: (i32, i32, i32, i32)) -> (f32, f32) {
    crate::display::screen_px_to_norm_rect(
        sx,
        sy,
        crate::display::DisplayRectPx::from_tuple(bounds),
    )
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
    suppressed_keycodes: HashSet<u16>,
    active_keycodes: HashSet<u16>,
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
            suppressed_keycodes: HashSet::new(),
            active_keycodes: HashSet::new(),
        }
    }

    pub(crate) fn unlock_canceller(&self) -> UnlockCanceller {
        self.unlock_canceller.clone()
    }

    pub(crate) fn cancel_session_unlock(&self) {
        self.unlock_canceller.end_session();
    }

    /// Returns `true` when the Winlogon lock curtain has not been recently woken within
    /// [`LOCK_WAKE_COOLDOWN_MS`] and should be dismissed before typing credentials.
    pub(crate) fn should_wake_lock_curtain_now(&self) -> bool {
        let now_ms = elapsed_ms(self.session_start).max(1);
        let prev_wake = self.last_lock_wake_ms.load(Ordering::Relaxed);
        should_wake_lock_curtain(prev_wake, now_ms)
    }

    /// Clears the lock-curtain wake cooldown on desktop state transitions (entering `Locked` /
    /// `PreLogon` or `Interactive`) so a quick re-lock within [`LOCK_WAKE_COOLDOWN_MS`] (`3.5s`)
    /// never skips waking the new lock curtain.
    pub(crate) fn reset_lock_wake_cooldown(&self) {
        self.last_lock_wake_ms.store(0, Ordering::Relaxed);
    }

    /// Launches a dedicated short-lived `"vela-win-unlock"` OS thread to type `secret` onto
    /// `"Winlogon"` (`PreLogon | Locked`) with zeroizing memory hygiene and instant cancellation
    /// on desktop transition or session teardown. Never logs `secret`.
    pub(crate) fn spawn_winlogon_unlock_attempt(
        &self,
        secret: Zeroizing<String>,
        wake_curtain_first: bool,
        auto_submit: bool,
        force_replace_active: bool,
        platform: &Arc<dyn HostPlatform>,
        last_remote_input_ms: &AtomicU64,
    ) -> std::result::Result<(), &'static str> {
        let now_ms = elapsed_ms(self.session_start).max(1);
        last_remote_input_ms.store(now_ms, Ordering::Relaxed);
        if !force_replace_active && self.unlock_typing_active.swap(true, Ordering::SeqCst) {
            return Err("UNLOCK_ALREADY_IN_PROGRESS");
        }
        if force_replace_active {
            self.unlock_typing_active.store(true, Ordering::SeqCst);
        }
        let Some(cancel_token) = self.unlock_canceller.begin_attempt() else {
            self.unlock_typing_active.store(false, Ordering::SeqCst);
            return Err("SESSION_CLOSED");
        };
        self.last_lock_wake_ms.store(now_ms, Ordering::Relaxed);
        let plat_u = Arc::clone(platform);
        let typing_flag = Arc::clone(&self.unlock_typing_active);
        let wake_ref = Arc::clone(&self.last_lock_wake_ms);
        let start = self.session_start;
        if std::thread::Builder::new()
            .name("vela-win-unlock".to_string())
            .spawn(move || {
                let _reset_guard = ResetAtomicBoolOnDrop(typing_flag);
                plat_u.inject_winlogon_unlock_text(
                    secret.as_str(),
                    wake_curtain_first,
                    auto_submit,
                    cancel_token,
                );
                wake_ref.store(elapsed_ms(start).max(1), Ordering::Relaxed);
            })
            .is_err()
        {
            self.unlock_typing_active.store(false, Ordering::SeqCst);
            return Err("THREAD_SPAWN_FAILED");
        }
        Ok(())
    }

    /// Handles one `ControlMessage::Input(event)` and returns `true` when auto-follow should be
    /// nudged after a short input debounce.
    ///
    /// Routes direct input via [`DesktopCoordinator::required_input_policy`] (`DefaultOnly` on
    /// `Interactive` after 1st IDR; `WinlogonOnly` on `PreLogon | Locked` after 1st lock still
    /// and `SecurePrompt` after 1st lock still + 250ms UAC guard; `None` on `Transitioning |
    /// AccessDenied`), checks `SendSAS` BEFORE `required_input_policy`, bypasses `FocusArbitrator`
    /// on `PreLogon | Locked`, and stops input cleanly whenever the bound display disappeared.
    pub(crate) async fn handle_input_event(
        &mut self,
        event: InputEvent,
        session: &Arc<VelaSession>,
        platform: &Arc<dyn HostPlatform>,
        desktop_coordinator: &Arc<DesktopCoordinator>,
        last_remote_input_ms: &AtomicU64,
    ) -> Result<bool> {
        let mut trigger_auto_follow = false;
        let desktop_state = desktop_coordinator.state();
        let target_missing = platform.is_display_target_missing();
        let input_policy = if target_missing {
            None
        } else {
            desktop_coordinator.required_input_policy()
        };
        let normal_default_allowed = desktop_coordinator.allows_normal_input() && !target_missing;
        let bypass_focus_borrow = matches!(
            desktop_state,
            DesktopState::PreLogon | DesktopState::Locked | DesktopState::SecurePrompt
        );
        match event {
            InputEvent::PointerButton {
                x_norm,
                y_norm,
                button,
                down: true,
                use_current_pos,
            } => {
                let Some(policy) = input_policy else {
                    return Ok(false);
                };
                let bounds = platform.target_monitor_bounds();
                if !bypass_focus_borrow
                    && platform.check_focus_click(false) == FocusDecision::RequireBorrow
                {
                    record_input_focus_drop();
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
                    platform.inject_input_with_policy(
                        &InputEvent::PointerButton {
                            x_norm,
                            y_norm,
                            button,
                            down: true,
                            use_current_pos,
                        },
                        policy,
                    );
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
                    let Some(policy) = input_policy else {
                        self.left_down_px = None;
                        return Ok(false);
                    };
                    last_remote_input_ms
                        .store(elapsed_ms(self.session_start).max(1), Ordering::Relaxed);
                    platform.record_remote_input();
                    platform.inject_input_with_policy(
                        &InputEvent::PointerButton {
                            x_norm,
                            y_norm,
                            button,
                            down: false,
                            use_current_pos,
                        },
                        policy,
                    );
                    let mut allow_auto_follow = true;
                    if button == MouseButton::Left
                        && let Some(down_px) = self.left_down_px.take()
                    {
                        if normal_default_allowed {
                            let bounds = platform.target_monitor_bounds();
                            let up_px = if use_current_pos {
                                match platform.current_cursor_screen_pos() {
                                    Some(pos) if is_point_in_monitor(pos, bounds) => pos,
                                    Some(_) => {
                                        apply_clamped_delta_in_monitor(None, 0.0, 0.0, bounds)
                                    }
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
                        } else {
                            allow_auto_follow = false;
                        }
                    }
                    if allow_auto_follow && normal_default_allowed {
                        trigger_auto_follow = true;
                    }
                }
            }
            InputEvent::ConfirmFocusBorrow {
                x_norm,
                y_norm,
                button,
            } => {
                let Some(policy) = input_policy else {
                    return Ok(false);
                };
                self.suppressed_button_mask &= !mouse_button_bit(button);
                self.left_down_px = None;
                last_remote_input_ms
                    .store(elapsed_ms(self.session_start).max(1), Ordering::Relaxed);
                platform.confirm_focus_borrow();
                platform.record_remote_input();
                platform.inject_input_with_policy(
                    &InputEvent::ConfirmFocusBorrow {
                        x_norm,
                        y_norm,
                        button,
                    },
                    policy,
                );
                if normal_default_allowed {
                    if button == MouseButton::Left {
                        let bounds = platform.target_monitor_bounds();
                        let (sx, sy) = norm_to_screen_px(x_norm, y_norm, bounds);
                        platform.probe_editable_focus_after_click(sx, sy, bounds);
                    }
                    trigger_auto_follow = true;
                }
            }
            InputEvent::SemanticTap { x_norm, y_norm } => {
                let Some(policy) = input_policy else {
                    return Ok(false);
                };
                if !bypass_focus_borrow
                    && platform.check_focus_click(false) == FocusDecision::RequireBorrow
                {
                    record_input_focus_drop();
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
                    platform.inject_input_with_policy(
                        &InputEvent::SemanticTap { x_norm, y_norm },
                        policy,
                    );
                    if normal_default_allowed {
                        let bounds = platform.target_monitor_bounds();
                        let (sx, sy) = norm_to_screen_px(x_norm, y_norm, bounds);
                        platform.probe_editable_focus_after_click(sx, sy, bounds);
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
                let sas = is_sas_key_chord(mac_keycode, modifiers);
                if sas {
                    if !desktop_coordinator.allows_sas_chord() {
                        return Ok(false);
                    }
                    let now_ms = elapsed_ms(self.session_start).max(1);
                    if down {
                        self.last_lock_wake_ms.store(now_ms, Ordering::Relaxed);
                    }
                    last_remote_input_ms.store(now_ms, Ordering::Relaxed);
                    platform.record_remote_input();
                    platform.inject_input(&InputEvent::Key {
                        mac_keycode,
                        modifiers,
                        down,
                    });
                    if down {
                        platform.wake_lock_monitor();
                    }
                    return Ok(false);
                }
                let Some(policy) = input_policy else {
                    return Ok(false);
                };
                if !bypass_focus_borrow {
                    if down {
                        if platform.check_focus_click(false) == FocusDecision::RequireBorrow {
                            record_input_focus_drop();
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
                } else if down {
                    self.suppressed_keycodes.remove(&mac_keycode);
                    self.active_keycodes.insert(mac_keycode);
                } else {
                    self.suppressed_keycodes.remove(&mac_keycode);
                    self.active_keycodes.remove(&mac_keycode);
                }
                let now_ms = elapsed_ms(self.session_start).max(1);
                last_remote_input_ms.store(now_ms, Ordering::Relaxed);
                platform.record_remote_input();
                platform.inject_input_with_policy(
                    &InputEvent::Key {
                        mac_keycode,
                        modifiers,
                        down,
                    },
                    policy,
                );
                if down && normal_default_allowed {
                    trigger_auto_follow = true;
                }
            }
            InputEvent::TextCommit {
                text,
                bracketed_paste_if_multiline,
            } => {
                if matches!(desktop_state, DesktopState::PreLogon | DesktopState::Locked) {
                    if !desktop_coordinator.allows_winlogon_unlock_input() {
                        return Ok(false);
                    }
                    let secret = Zeroizing::new(text);
                    if !secret.is_empty() {
                        let now_ms = elapsed_ms(self.session_start).max(1);
                        let prev_wake = self.last_lock_wake_ms.load(Ordering::Relaxed);
                        let need_wake = should_wake_lock_curtain(prev_wake, now_ms);
                        let _ = self.spawn_winlogon_unlock_attempt(
                            secret,
                            need_wake,
                            true,
                            false,
                            platform,
                            last_remote_input_ms,
                        );
                    }
                } else {
                    let Some(policy) = input_policy else {
                        return Ok(false);
                    };
                    if text.is_empty() {
                        return Ok(false);
                    }
                    if !bypass_focus_borrow
                        && platform.check_focus_click(false) == FocusDecision::RequireBorrow
                    {
                        record_input_focus_drop();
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
                    platform.inject_input_with_policy(
                        &InputEvent::TextCommit {
                            text,
                            bracketed_paste_if_multiline: bracketed_paste_if_multiline
                                && policy == DesktopSwitchPolicy::DefaultOnly,
                        },
                        policy,
                    );
                }
            }
            other => {
                let Some(policy) = input_policy else {
                    return Ok(false);
                };
                last_remote_input_ms
                    .store(elapsed_ms(self.session_start).max(1), Ordering::Relaxed);
                platform.record_remote_input();
                platform.inject_input_with_policy(&other, policy);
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
        if matches!(pkt.op_kind(), Ok(FastInputOp::GamepadState)) {
            // Virtual gamepads do not steal mouse/keyboard focus and must never drop button-up
            // or neutral stick resets while local HID is active.
            return true;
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

/// Lossless cumulative `PointerDelta` gap-recovery state for unreliable `0x15` datagrams.
///
/// When `FastInputPacket::flags` carries [`POINTER_DELTA_FLAG_CUMULATIVE`] (`0x02`), `aux` holds a
/// monotonic wrapping `u16` sequence number, `(f0, f1)` carry the incremental `(dx, dy)` for that
/// packet, and `(f2, f3)` carry monotonic cumulative `(cum_dx, cum_dy)` totals.
///
/// - Consecutive packets (`diff == 1`) pass `(f0, f1)` directly at full `f32` precision.
/// - Dropped datagrams (`diff > 1`) recover exact net displacement `(cum - last_cum)` automatically
///   on the very next arriving packet.
/// - Duplicate or out-of-order datagrams (`diff == 0 || diff >= 32_768`) are rejected with zero
///   double-counting.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PointerDeltaCumState {
    last: Option<(u16, f32, f32)>,
    gaps_recovered: u64,
    packets_recovered: u64,
    out_of_order_dropped: u64,
}

impl PointerDeltaCumState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.last = None;
    }

    pub fn gaps_recovered(&self) -> u64 {
        self.gaps_recovered
    }

    pub fn packets_recovered(&self) -> u64 {
        self.packets_recovered
    }

    pub fn out_of_order_dropped(&self) -> u64 {
        self.out_of_order_dropped
    }

    /// Advances cumulative baseline for a suppressed/dropped `PointerDelta` packet (e.g. during
    /// `FocusDecision::RequireBorrow` or desktop freeze) without emitting displacement, so resuming
    /// never replays suppressed motion in one jump.
    pub fn discard_packet(&mut self, pkt: &FastInputPacket) {
        if (pkt.flags & POINTER_DELTA_FLAG_CUMULATIVE) == 0 {
            self.last = None;
            return;
        }
        if pkt.aux == 0 || !pkt.f2.is_finite() || !pkt.f3.is_finite() {
            return;
        }
        let seq = pkt.aux;
        match self.last {
            None => {
                self.last = Some((seq, pkt.f2, pkt.f3));
            }
            Some((prev_seq, _, _)) => {
                let diff = seq.wrapping_sub(prev_seq);
                if diff != 0 && diff < 32_768 {
                    self.last = Some((seq, pkt.f2, pkt.f3));
                }
            }
        }
    }

    /// Resolves one incoming `PointerDelta` packet into `(effective_pkt, recovered_missing_packets)`,
    /// returning `None` for duplicate or stale out-of-order packets.
    pub fn resolve(&mut self, pkt: &FastInputPacket) -> Option<(FastInputPacket, u64)> {
        if (pkt.flags & POINTER_DELTA_FLAG_CUMULATIVE) == 0 {
            self.last = None;
            return Some((*pkt, 0));
        }
        let inc_x = if pkt.f0.is_finite() { pkt.f0 } else { 0.0 };
        let inc_y = if pkt.f1.is_finite() { pkt.f1 } else { 0.0 };
        let cum_x = pkt.f2;
        let cum_y = pkt.f3;
        if pkt.aux == 0 || !cum_x.is_finite() || !cum_y.is_finite() {
            let mut out = *pkt;
            out.f0 = inc_x;
            out.f1 = inc_y;
            return Some((out, 0));
        }

        let seq = pkt.aux;
        match self.last {
            None => {
                self.last = Some((seq, cum_x, cum_y));
                let mut out = *pkt;
                out.f0 = inc_x;
                out.f1 = inc_y;
                Some((out, 0))
            }
            Some((prev_seq, prev_cum_x, prev_cum_y)) => {
                let diff = seq.wrapping_sub(prev_seq);
                if diff == 0 || diff >= 32_768 {
                    self.out_of_order_dropped = self.out_of_order_dropped.saturating_add(1);
                    return None;
                }
                let (out_dx, out_dy, recovered) = if diff == 1 {
                    (inc_x, inc_y, 0)
                } else {
                    let rec_dx = cum_x - prev_cum_x;
                    let rec_dy = cum_y - prev_cum_y;
                    let valid = rec_dx.is_finite()
                        && rec_dy.is_finite()
                        && rec_dx.abs() <= 100_000.0
                        && rec_dy.abs() <= 100_000.0;
                    if valid {
                        // Treat 65535 -> 1 zero-skip sequence wrap with matching delta as normal.
                        let is_zero_skip_wrap = prev_seq == u16::MAX
                            && seq == 1
                            && (rec_dx - inc_x).abs() < 1e-2
                            && (rec_dy - inc_y).abs() < 1e-2;
                        if is_zero_skip_wrap {
                            (inc_x, inc_y, 0)
                        } else {
                            let missing = u64::from(diff - 1);
                            self.gaps_recovered = self.gaps_recovered.saturating_add(1);
                            self.packets_recovered = self.packets_recovered.saturating_add(missing);
                            (rec_dx, rec_dy, missing)
                        }
                    } else {
                        (inc_x, inc_y, 0)
                    }
                };
                self.last = Some((seq, cum_x, cum_y));
                let mut out = *pkt;
                out.f0 = out_dx;
                out.f1 = out_dy;
                Some((out, recovered))
            }
        }
    }
}

/// Spawns the dedicated binary `FastInputPacket` (`0x05`) receiver task for one `VelaSession`.
///
/// Cumulative `0x15` `PointerDelta` gap recovery is already performed authoritatively inside
/// `VelaSession::recv_fast_input()`, so zero duplicate `PointerDeltaCumState` runs here.
/// Routes fast pointer/scroll/stylus input through [`DesktopCoordinator::required_input_policy`]
/// (`DefaultOnly` on `Interactive`, `WinlogonOnly` on `PreLogon | Locked | SecurePrompt` once
/// unfrozen, and blocked on `Transitioning | AccessDenied`), bypasses `FocusArbitrator` on
/// `PreLogon | Locked`, and restricts virtual gamepads strictly to `Interactive`.
pub(crate) fn spawn_fast_input_task(
    session: Arc<VelaSession>,
    platform: Arc<dyn HostPlatform>,
    session_start: Instant,
    desktop_coordinator: Arc<DesktopCoordinator>,
    last_remote_input_ms: Arc<AtomicU64>,
    host_auth: Option<Arc<HostAuthManager>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut stylus_gate = FastInputStylusGate::new();
        while let Ok(pkt) = session.recv_fast_input().await {
            if let Some(ref auth) = host_auth
                && let Some(peer_id) = session.peer_auth_id()
                && auth.permission_tier(peer_id) == ClientPermissionTier::ObserveOnly
            {
                continue;
            }
            let target_missing = platform.is_display_target_missing();
            let is_gamepad = matches!(pkt.op_kind(), Ok(FastInputOp::GamepadState));
            if is_gamepad {
                if !desktop_coordinator.allows_normal_input() || target_missing {
                    let _ = stylus_gate.should_forward(&pkt, true, FocusDecision::Allow);
                    continue;
                }
                last_remote_input_ms.store(elapsed_ms(session_start).max(1), Ordering::Relaxed);
                platform.record_remote_input();
                platform.inject_fast_input_with_policy(&pkt, DesktopSwitchPolicy::DefaultOnly);
                continue;
            }
            let input_policy = if target_missing {
                None
            } else {
                desktop_coordinator.required_input_policy()
            };
            let Some(policy) = input_policy else {
                let _ = stylus_gate.should_forward(&pkt, true, FocusDecision::Allow);
                continue;
            };
            let bypass_focus = matches!(
                desktop_coordinator.state(),
                DesktopState::PreLogon | DesktopState::Locked | DesktopState::SecurePrompt
            );
            let decision = if bypass_focus {
                FocusDecision::Allow
            } else {
                platform.check_focus_click(false)
            };
            if !stylus_gate.should_forward(&pkt, false, decision) {
                if decision == FocusDecision::RequireBorrow {
                    record_input_focus_drop();
                }
                continue;
            }
            if decision != FocusDecision::RequireBorrow {
                last_remote_input_ms.store(elapsed_ms(session_start).max(1), Ordering::Relaxed);
            }
            platform.record_remote_input();
            platform.inject_fast_input_with_policy(&pkt, policy);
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
        let desktop_coord = Arc::new(DesktopCoordinator::new(
            1,
            &crate::lock_screen::LockStateSnapshot::default(),
            crate::lock_screen::DesktopCapabilities::default(),
        ));
        let last_input = Arc::new(AtomicU64::new(0));
        let task = spawn_fast_input_task(
            Arc::clone(&server_session),
            Arc::clone(&platform) as Arc<dyn HostPlatform>,
            Instant::now(),
            Arc::clone(&desktop_coord),
            Arc::clone(&last_input),
            None,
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
            _cancel: Arc<AtomicBool>,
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
        let desktop_coord = Arc::new(DesktopCoordinator::new(
            1,
            &crate::lock_screen::LockStateSnapshot::default(),
            crate::lock_screen::DesktopCapabilities::from_system_privilege(true),
        ));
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
                &desktop_coord,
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
                    &desktop_coord,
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
                    &desktop_coord,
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
                &desktop_coord,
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
                    &desktop_coord,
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
                &desktop_coord,
                &last_remote_ms,
            )
            .await
            .unwrap();
        assert_eq!(platform.injected.lock().unwrap().len(), 3);

        // 5. Locked Winlogon desktop TextCommit bypasses RequireBorrow and unlocks cleanly
        desktop_coord.on_state_change(&crate::lock_screen::LockStateSnapshot {
            state: crate::lock_screen::DesktopState::Locked,
            locked: true,
            secure_desktop: true,
            desktop_name: "Winlogon".into(),
            service_unlock_available: true,
            suggested_username: String::new(),
        });
        let _ = state
            .handle_input_event(
                InputEvent::TextCommit {
                    text: "998877".into(),
                    bracketed_paste_if_multiline: false,
                },
                &server_session,
                &platform_dyn,
                &desktop_coord,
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

    #[test]
    fn fast_input_gate_allows_gamepad_during_require_borrow_and_blocks_while_locked() {
        let mut gate = FastInputStylusGate::new();
        let gp_pkt = vela_protocol::GamepadState {
            slot: 0,
            buttons: vela_protocol::GAMEPAD_BTN_SOUTH,
            lx: 0.5,
            ly: -0.5,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 255,
        }
        .to_fast_packet(true);

        assert!(gate.should_forward(&gp_pkt, false, FocusDecision::Allow));
        assert!(gate.should_forward(&gp_pkt, false, FocusDecision::RequireBorrow));
        assert!(!gate.should_forward(&gp_pkt, true, FocusDecision::Allow));
    }

    #[test]
    fn cumulative_pointer_delta_recovers_dropped_datagrams_and_rejects_out_of_order() {
        let mut state = PointerDeltaCumState::new();
        let make_pkt = |seq: u16, dx: f32, dy: f32, cum_x: f32, cum_y: f32| FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: POINTER_DELTA_FLAG_CUMULATIVE | vela_protocol::POINTER_DELTA_FLAG_RAW_RELATIVE,
            aux: seq,
            f0: dx,
            f1: dy,
            f2: cum_x,
            f3: cum_y,
            f4: 0.0,
        };

        // 1. Initial packet initializes baseline without jumping by prior cum totals.
        let (p1, rec1) = state
            .resolve(&make_pkt(10, 4.0, -2.0, 1004.0, 498.0))
            .expect("first packet must pass");
        assert_eq!(rec1, 0);
        assert!((p1.f0 - 4.0).abs() < 1e-6);
        assert!((p1.f1 - -2.0).abs() < 1e-6);

        // 2. Packets 11 (+5, +3) and 12 (+7, -1) are dropped in flight; packet 13 (+2, +4) arrives!
        //    Exact net displacement: dx = 5 + 7 + 2 = 14, dy = 3 - 1 + 4 = 6.
        let (p13, rec13) = state
            .resolve(&make_pkt(13, 2.0, 4.0, 1018.0, 504.0))
            .expect("gap packet must recover missing delta");
        assert_eq!(rec13, 2);
        assert!((p13.f0 - 14.0).abs() < 1e-6);
        assert!((p13.f1 - 6.0).abs() < 1e-6);
        assert_eq!(state.gaps_recovered(), 1);
        assert_eq!(state.packets_recovered(), 2);

        // 3. Delayed out-of-order packet 12 and duplicate packet 13 MUST be dropped (0 double-count).
        assert!(
            state
                .resolve(&make_pkt(12, 7.0, -1.0, 1016.0, 500.0))
                .is_none()
        );
        assert!(
            state
                .resolve(&make_pkt(13, 2.0, 4.0, 1018.0, 504.0))
                .is_none()
        );
        assert_eq!(state.out_of_order_dropped(), 2);

        // 4. 16-bit wraparound across 65535 -> 0 -> 2 with packet 0 & 1 dropped recovers cleanly.
        state.reset();
        let _ = state
            .resolve(&make_pkt(65_535, 1.0, 1.0, 50.0, 20.0))
            .unwrap();
        let (p_wrap, rec_wrap) = state
            .resolve(&make_pkt(2, 3.0, -1.0, 62.0, 15.0))
            .expect("wraparound gap must recover");
        assert_eq!(rec_wrap, 2);
        assert!((p_wrap.f0 - 12.0).abs() < 1e-6);
        assert!((p_wrap.f1 - -5.0).abs() < 1e-6);

        // 5. Suppressed packets discarded during RequireBorrow advance baseline without jump on resume.
        state.discard_packet(&make_pkt(3, 50.0, 50.0, 112.0, 65.0));
        let (p4, rec4) = state
            .resolve(&make_pkt(4, 3.0, 2.0, 115.0, 67.0))
            .expect("post-suppression packet must emit only its own delta");
        assert_eq!(rec4, 0);
        assert!((p4.f0 - 3.0).abs() < 1e-6);
        assert!((p4.f1 - 2.0).abs() < 1e-6);

        // 6. aux == 0 with CUMULATIVE flag passes through as incremental without poisoning baseline.
        let mut aux_zero_state = PointerDeltaCumState::new();
        let (z1, zr1) = aux_zero_state
            .resolve(&make_pkt(0, 2.5, -1.5, 2.5, -1.5))
            .expect("first aux==0 packet must pass");
        let (z2, zr2) = aux_zero_state
            .resolve(&make_pkt(0, 3.0, 4.0, 5.5, 2.5))
            .expect("second aux==0 packet must not be dropped as duplicate");
        assert_eq!((zr1, zr2), (0, 0));
        assert!((z1.f0 - 2.5).abs() < 1e-6 && (z1.f1 - -1.5).abs() < 1e-6);
        assert!((z2.f0 - 3.0).abs() < 1e-6 && (z2.f1 - 4.0).abs() < 1e-6);
    }

    #[tokio::test]
    async fn recv_fast_input_and_pointer_delta_cum_state_are_idempotent_across_drops_borrow_and_reconnect()
     {
        let make_pkt = |seq: u16, dx: f32, dy: f32, cum_x: f32, cum_y: f32| FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: POINTER_DELTA_FLAG_CUMULATIVE | vela_protocol::POINTER_DELTA_FLAG_RAW_RELATIVE,
            aux: seq,
            f0: dx,
            f1: dy,
            f2: cum_x,
            f3: cum_y,
            f4: 0.0,
        };

        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        async fn connect_pair(
            server: Arc<VelaServer>,
            addr: std::net::SocketAddr,
            fp: &str,
        ) -> (VelaSession, Arc<VelaSession>) {
            let accept_task = tokio::spawn(async move { Arc::new(server.accept().await.unwrap()) });
            let (client, _, _) = connect_race(&[addr], Some(fp), Duration::from_secs(3))
                .await
                .expect("connect");
            client
                .send_control(&ControlMessage::Ping { ts_us: 1 })
                .await
                .expect("open control stream");
            let server_session = accept_task.await.unwrap();
            (client, server_session)
        }

        async fn wait_count(plat: &StylusGateMockPlatform, expected: usize) {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if plat.fast_inputs.lock().unwrap().len() >= expected {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!(
                "timed out waiting for {} fast inputs (got {})",
                expected,
                plat.fast_inputs.lock().unwrap().len()
            );
        }

        let (client1, server_session1) = connect_pair(Arc::clone(&server), addr, &fp).await;
        let platform1 = Arc::new(StylusGateMockPlatform {
            require_borrow: AtomicBool::new(false),
            fast_inputs: Mutex::new(Vec::new()),
        });
        let desktop_coord = Arc::new(DesktopCoordinator::new(
            1,
            &crate::lock_screen::LockStateSnapshot::default(),
            crate::lock_screen::DesktopCapabilities::default(),
        ));
        let last_remote = Arc::new(AtomicU64::new(0));
        let task1 = spawn_fast_input_task(
            Arc::clone(&server_session1),
            Arc::clone(&platform1) as Arc<dyn HostPlatform>,
            Instant::now(),
            Arc::clone(&desktop_coord),
            Arc::clone(&last_remote),
            None,
        );

        // 1. First packet must not be dropped and must emit exact incremental delta.
        client1
            .send_fast_input(make_pkt(1, 4.0, -2.0, 4.0, -2.0))
            .await
            .unwrap();
        wait_count(&platform1, 1).await;

        // 2. Simulate dropped seq=2 (+10, +3 -> cum 14, +1); seq=3 (+2, +4 -> cum 16, +5) arrives.
        //    recv_fast_input resolves (12, 7) and PointerDeltaCumState must remain idempotent:
        //    ZERO double-delta (must emit (12, 7), not (24, 14)!).
        client1
            .send_fast_input(make_pkt(3, 2.0, 4.0, 16.0, 5.0))
            .await
            .unwrap();
        wait_count(&platform1, 2).await;

        // 3. Stale/duplicate seq=2 and seq=3 must be dropped with zero injection.
        client1
            .send_fast_input(make_pkt(2, 10.0, 3.0, 14.0, 1.0))
            .await
            .unwrap();
        client1
            .send_fast_input(make_pkt(3, 2.0, 4.0, 16.0, 5.0))
            .await
            .unwrap();

        // 4. RequireBorrow discards seq=4 (+50, +50 -> cum 66, 55), advancing baseline without jump.
        platform1.require_borrow.store(true, Ordering::SeqCst);
        client1
            .send_fast_input(make_pkt(4, 50.0, 50.0, 66.0, 55.0))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(platform1.fast_inputs.lock().unwrap().len(), 2);

        // 5. After RequireBorrow clears, seq=5 (+3, +2 -> cum 69, 57) must emit ONLY (3, 2),
        //    and dropping seq=6 (+7, -1 -> cum 76, 56) before seq=7 (+1, +4 -> cum 77, 60)
        //    must recover exact (8, 3) with zero drift.
        platform1.require_borrow.store(false, Ordering::SeqCst);
        client1
            .send_fast_input(make_pkt(5, 3.0, 2.0, 69.0, 57.0))
            .await
            .unwrap();
        wait_count(&platform1, 3).await;
        client1
            .send_fast_input(make_pkt(7, 1.0, 4.0, 77.0, 60.0))
            .await
            .unwrap();
        wait_count(&platform1, 4).await;

        {
            let got = platform1.fast_inputs.lock().unwrap();
            assert_eq!(got.len(), 4);
            assert!((got[0].f0 - 4.0).abs() < 1e-5 && (got[0].f1 - -2.0).abs() < 1e-5);
            assert!((got[1].f0 - 12.0).abs() < 1e-5 && (got[1].f1 - 7.0).abs() < 1e-5);
            assert!((got[2].f0 - 3.0).abs() < 1e-5 && (got[2].f1 - 2.0).abs() < 1e-5);
            assert!((got[3].f0 - 8.0).abs() < 1e-5 && (got[3].f1 - 3.0).abs() < 1e-5);
        }

        drop(client1);
        task1.abort();
        let _ = task1.await;

        // 6. Fresh reconnect with reset client seq=1 must NOT drop the first packet or drift from
        //    the prior session's cumulative baseline.
        let (client2, server_session2) = connect_pair(Arc::clone(&server), addr, &fp).await;
        let platform2 = Arc::new(StylusGateMockPlatform {
            require_borrow: AtomicBool::new(false),
            fast_inputs: Mutex::new(Vec::new()),
        });
        let task2 = spawn_fast_input_task(
            Arc::clone(&server_session2),
            Arc::clone(&platform2) as Arc<dyn HostPlatform>,
            Instant::now(),
            desktop_coord,
            last_remote,
            None,
        );
        client2
            .send_fast_input(make_pkt(1, 6.0, -3.0, 6.0, -3.0))
            .await
            .unwrap();
        wait_count(&platform2, 1).await;
        {
            let got2 = platform2.fast_inputs.lock().unwrap();
            assert_eq!(got2.len(), 1);
            assert!((got2[0].f0 - 6.0).abs() < 1e-5 && (got2[0].f1 - -3.0).abs() < 1e-5);
        }
        drop(client2);
        task2.abort();
        let _ = task2.await;
    }

    #[test]
    fn reset_lock_wake_cooldown_forces_curtain_wake_on_quick_relock() {
        let state = SessionInputState::new(Instant::now());
        assert!(
            state.should_wake_lock_curtain_now(),
            "fresh session must wake lock curtain"
        );
        // Simulate recent SAS/unlock attempt stamping last_lock_wake_ms within 3.5s cooldown.
        let now_ms = elapsed_ms(state.session_start).max(1);
        state.last_lock_wake_ms.store(now_ms, Ordering::Relaxed);
        assert!(
            !state.should_wake_lock_curtain_now(),
            "second attempt within 3.5s on the same lock screen skips redundant curtain wake"
        );

        // Desktop transitions (unlock -> quick re-lock within 3.5s) call reset_lock_wake_cooldown().
        state.reset_lock_wake_cooldown();
        assert!(
            state.should_wake_lock_curtain_now(),
            "after desktop transition reset, new lock screen must wake curtain immediately"
        );
    }

    #[tokio::test]
    async fn secure_prompt_bypasses_focus_borrow_for_system_and_blocks_user_mode() {
        use crate::lock_screen::{DesktopCapabilities, LockStateSnapshot};
        use crate::windows_mgr::interaction::FocusDecision;
        use std::time::Duration;

        struct UacInputMockPlatform {
            require_borrow: AtomicBool,
            injected: Mutex<Vec<(InputEvent, DesktopSwitchPolicy)>>,
        }
        impl HostPlatform for UacInputMockPlatform {
            fn host_name(&self) -> String {
                "WIN-UAC".into()
            }
            fn p2p_endpoint_id(&self) -> String {
                "p2p-uac".into()
            }
            fn downloads_dir(&self) -> std::path::PathBuf {
                std::env::temp_dir()
            }
            fn display_status(&self) -> crate::display::DisplayModeStatus {
                crate::display::DisplayModeStatus::default()
            }
            fn clipboard_sync_enabled(&self) -> bool {
                false
            }
            fn inject_input(&self, _event: &InputEvent) {}
            fn inject_input_with_policy(&self, event: &InputEvent, policy: DesktopSwitchPolicy) {
                self.injected.lock().unwrap().push((event.clone(), policy));
            }
            fn inject_fast_input(&self, _pkt: &FastInputPacket) {}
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
            fn check_focus_click(&self, _force_borrow: bool) -> FocusDecision {
                if self.require_borrow.load(Ordering::SeqCst) {
                    FocusDecision::RequireBorrow
                } else {
                    FocusDecision::Allow
                }
            }
        }

        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let srv = Arc::clone(&server);
        let accept_task = tokio::spawn(async move { Arc::new(srv.accept().await.unwrap()) });
        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect");
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .expect("open control stream");
        let server_session = accept_task.await.unwrap();
        let platform = Arc::new(UacInputMockPlatform {
            require_borrow: AtomicBool::new(true),
            injected: Mutex::new(Vec::new()),
        });
        let plat_dyn: Arc<dyn HostPlatform> = Arc::clone(&platform) as Arc<dyn HostPlatform>;
        let last_remote = Arc::new(AtomicU64::new(0));
        let mut input_state = SessionInputState::new(Instant::now());

        let uac_snap = LockStateSnapshot {
            locked: false,
            state: DesktopState::SecurePrompt,
            desktop_name: "Winlogon".into(),
            service_unlock_available: true,
            ..LockStateSnapshot::default()
        };

        // 1. User-mode (system=false, can_switch_desktop=false): SecurePrompt strictly blocks input.
        let user_coord = Arc::new(DesktopCoordinator::new(
            1,
            &uac_snap,
            DesktopCapabilities::from_system_privilege(false),
        ));
        let _ = input_state
            .handle_input_event(
                InputEvent::PointerButton {
                    x_norm: 0.5,
                    y_norm: 0.6,
                    button: MouseButton::Left,
                    down: true,
                    use_current_pos: false,
                },
                &server_session,
                &plat_dyn,
                &user_coord,
                &last_remote,
            )
            .await
            .unwrap();
        assert!(
            platform.injected.lock().unwrap().is_empty(),
            "unprivileged user mode must never inject into SecurePrompt"
        );

        // 2. Service-mode (system=true): after 1st UAC still + 250ms guard, click + key bypass
        //    FocusArbitrator (even under RequireBorrow) and route strictly to WinlogonOnly!
        let sys_coord = Arc::new(DesktopCoordinator::new(
            1,
            &uac_snap,
            DesktopCapabilities::from_system_privilege(true),
        ));
        assert!(sys_coord.mark_lock_still_delivered(sys_coord.epoch()));
        tokio::time::sleep(Duration::from_millis(260)).await;
        assert_eq!(
            sys_coord.required_input_policy(),
            Some(DesktopSwitchPolicy::WinlogonOnly)
        );

        let _ = input_state
            .handle_input_event(
                InputEvent::PointerButton {
                    x_norm: 0.48,
                    y_norm: 0.62,
                    button: MouseButton::Left,
                    down: true,
                    use_current_pos: false,
                },
                &server_session,
                &plat_dyn,
                &sys_coord,
                &last_remote,
            )
            .await
            .unwrap();
        let _ = input_state
            .handle_input_event(
                InputEvent::Key {
                    mac_keycode: 16, // 'Y' for Alt+Y
                    modifiers: crate::keymap::mac_modifiers::OPTION,
                    down: true,
                },
                &server_session,
                &plat_dyn,
                &sys_coord,
                &last_remote,
            )
            .await
            .unwrap();
        let injected = platform.injected.lock().unwrap();
        assert_eq!(injected.len(), 2);
        assert_eq!(injected[0].1, DesktopSwitchPolicy::WinlogonOnly);
        assert_eq!(injected[1].1, DesktopSwitchPolicy::WinlogonOnly);
    }
}
