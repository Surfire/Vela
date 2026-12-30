//! Win32 `SendInput` & synthetic Pen (`InjectSyntheticPointerInput`) dispatcher for mouse, wheel,
//! keyboard chords, native UTF-16 `KEYEVENTF_UNICODE` text injection (Chinese/Emoji),
//! `FastInputPacket` (`0x05`) binary pointer/scroll/stylus events, `SwitchSpace`, and `PinchZoom`.

use crate::keymap::{
    KeyTranslationMode, TranslatedKeyChord, is_extended_vk, pinch_zoom_chord, switch_space_chord,
    translate_key_chord, translate_key_chord_with_mode, vk,
};
use crate::windows_mgr::interaction::FocusArbitrator;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use vela_protocol::{
    FastInputOp, FastInputPacket, InputEvent, MouseButton, POINTER_DELTA_FLAG_RAW_RELATIVE,
    ScrollPhase,
};

/// One low-level Win32 keyboard transition emitted by `KeyboardStateTracker`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyAction {
    pub vk: u16,
    pub key_up: bool,
    pub is_extended: bool,
}

/// Returns `true` when `vk_code` is a standalone Windows modifier virtual key.
pub fn is_modifier_vk(vk_code: u16) -> bool {
    matches!(
        vk_code,
        vk::SHIFT
            | vk::CONTROL
            | vk::MENU
            | vk::LSHIFT
            | vk::RSHIFT
            | vk::LCONTROL
            | vk::RCONTROL
            | vk::LMENU
            | vk::RMENU
            | vk::LWIN
            | vk::RWIN
    )
}

#[derive(Clone, Debug)]
struct HeldKeyEntry {
    vk: u16,
    is_extended: bool,
    synth_mods: Vec<u16>,
}

/// Stateful keyboard modifier & chord hold tracker preventing premature modifier release on
/// hardware keyboards (`Shift+Arrow`, `Alt+Tab`) and stuck keys on remapped chords or disconnect.
#[derive(Default, Debug)]
pub struct KeyboardStateTracker {
    explicit_modifiers: HashSet<u16>,
    held_keys: HashMap<u16, HeldKeyEntry>,
    synthesized_mod_counts: HashMap<u16, usize>,
    translation_mode: KeyTranslationMode,
}

impl KeyboardStateTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_translation_mode(&mut self, mode: KeyTranslationMode) {
        self.translation_mode = mode;
    }

    pub fn translation_mode(&self) -> KeyTranslationMode {
        self.translation_mode
    }

    fn is_modifier_physically_down(&self, mod_vk: u16) -> bool {
        self.explicit_modifiers.contains(&mod_vk)
            || self
                .synthesized_mod_counts
                .get(&mod_vk)
                .copied()
                .unwrap_or(0)
                > 0
    }

    /// Processes a Vela `InputEvent::Key` (`mac_keycode`, `modifiers`, `down`) and returns the
    /// exact sequence of Win32 virtual-key press/release transitions to inject.
    pub fn process_key(&mut self, mac_keycode: u16, modifiers: u32, down: bool) -> Vec<KeyAction> {
        let mut actions = Vec::new();

        if !down {
            // Release using the originally pressed entry for `mac_keycode` first, even if
            // modifiers changed before key-up (e.g. `⌘Q` -> `Alt+F4` where `⌘` released early).
            if let Some(entry) = self.held_keys.remove(&mac_keycode) {
                actions.push(KeyAction {
                    vk: entry.vk,
                    key_up: true,
                    is_extended: entry.is_extended,
                });
                for mod_vk in entry.synth_mods.into_iter().rev() {
                    let remaining = self
                        .synthesized_mod_counts
                        .get_mut(&mod_vk)
                        .map(|c| {
                            *c = c.saturating_sub(1);
                            *c
                        })
                        .unwrap_or(0);
                    if remaining == 0 {
                        self.synthesized_mod_counts.remove(&mod_vk);
                        if !self.explicit_modifiers.contains(&mod_vk) {
                            actions.push(KeyAction {
                                vk: mod_vk,
                                key_up: true,
                                is_extended: is_extended_vk(mod_vk),
                            });
                        }
                    }
                }
                return actions;
            }
        }

        let Some(chord) =
            translate_key_chord_with_mode(mac_keycode, modifiers, self.translation_mode)
        else {
            return actions;
        };

        if is_modifier_vk(chord.key) {
            if down {
                let already_down = self.is_modifier_physically_down(chord.key);
                self.explicit_modifiers.insert(chord.key);
                if !already_down {
                    actions.push(KeyAction {
                        vk: chord.key,
                        key_up: false,
                        is_extended: chord.is_extended,
                    });
                }
            } else {
                let was_explicit = self.explicit_modifiers.remove(&chord.key);
                if was_explicit
                    && self
                        .synthesized_mod_counts
                        .get(&chord.key)
                        .copied()
                        .unwrap_or(0)
                        == 0
                {
                    actions.push(KeyAction {
                        vk: chord.key,
                        key_up: true,
                        is_extended: chord.is_extended,
                    });
                }
            }
            return actions;
        }

        if down {
            // Key auto-repeat while already held: re-emit primary key down without double-counting
            // synthesized modifiers.
            if let Some(existing) = self.held_keys.get(&mac_keycode) {
                actions.push(KeyAction {
                    vk: existing.vk,
                    key_up: false,
                    is_extended: existing.is_extended,
                });
                return actions;
            }

            let mut synth_mods = Vec::new();
            for &mod_vk in &chord.modifiers {
                if !self.explicit_modifiers.contains(&mod_vk) {
                    let count = self.synthesized_mod_counts.entry(mod_vk).or_insert(0);
                    if *count == 0 {
                        actions.push(KeyAction {
                            vk: mod_vk,
                            key_up: false,
                            is_extended: is_extended_vk(mod_vk),
                        });
                    }
                    *count += 1;
                    synth_mods.push(mod_vk);
                }
            }
            actions.push(KeyAction {
                vk: chord.key,
                key_up: false,
                is_extended: chord.is_extended,
            });
            self.held_keys.insert(
                mac_keycode,
                HeldKeyEntry {
                    vk: chord.key,
                    is_extended: chord.is_extended,
                    synth_mods,
                },
            );
        } else {
            // Key-up for a key we didn't track as held (e.g. reconnected mid-press): pass through.
            actions.push(KeyAction {
                vk: chord.key,
                key_up: true,
                is_extended: chord.is_extended,
            });
        }

        actions
    }

    /// Releases every tracked non-modifier key, synthesized chord modifier, and explicit modifier
    /// so no key can ever remain stuck down after a disconnect or focus loss.
    pub fn release_all(&mut self) -> Vec<KeyAction> {
        let mut actions = Vec::new();
        let mut held_codes: Vec<u16> = self.held_keys.keys().copied().collect();
        held_codes.sort_unstable();
        for mac_code in held_codes {
            if let Some(entry) = self.held_keys.remove(&mac_code) {
                actions.push(KeyAction {
                    vk: entry.vk,
                    key_up: true,
                    is_extended: entry.is_extended,
                });
            }
        }

        let mut mods: Vec<u16> = self
            .synthesized_mod_counts
            .keys()
            .copied()
            .chain(self.explicit_modifiers.iter().copied())
            .collect();
        mods.sort_unstable();
        mods.dedup();
        self.synthesized_mod_counts.clear();
        self.explicit_modifiers.clear();

        for mod_vk in mods {
            actions.push(KeyAction {
                vk: mod_vk,
                key_up: true,
                is_extended: is_extended_vk(mod_vk),
            });
        }
        actions
    }
}

/// One low-level pointer/pen release transition emitted by [`HeldPointerStateTracker::release_all`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerReleaseAction {
    MouseButtonUp(MouseButton),
    SyntheticPenUp {
        screen_x: i32,
        screen_y: i32,
        was_in_contact: bool,
        was_in_range: bool,
    },
    FallbackPenMouseLeftUp,
}

/// Stateful tracker for held remote mouse buttons (`Left`/`Right`/`Middle`) and synthetic `PT_PEN`
/// contact/range so disconnect, session teardown, and Win+L lock transitions release every held
/// pointer state cleanly without stranding mouse drags or pen ink.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeldPointerStateTracker {
    held_buttons_mask: u8,
    pen_in_contact: bool,
    pen_in_range: bool,
    pen_last_x: i32,
    pen_last_y: i32,
    pen_used_mouse_fallback: bool,
}

impl HeldPointerStateTracker {
    pub fn new() -> Self {
        Self::default()
    }

    fn button_bit(button: MouseButton) -> u8 {
        match button {
            MouseButton::Left => 1 << 0,
            MouseButton::Right => 1 << 1,
            MouseButton::Middle => 1 << 2,
        }
    }

    pub fn on_mouse_button(&mut self, button: MouseButton, down: bool) {
        let bit = Self::button_bit(button);
        if down {
            self.held_buttons_mask |= bit;
        } else {
            self.held_buttons_mask &= !bit;
        }
    }

    pub fn has_held_mouse_button(&self) -> bool {
        self.held_buttons_mask != 0
    }

    pub fn on_stylus_state(
        &mut self,
        screen_x: i32,
        screen_y: i32,
        in_contact: bool,
        in_range: bool,
        used_mouse_fallback: bool,
    ) {
        self.pen_last_x = screen_x;
        self.pen_last_y = screen_y;
        self.pen_in_contact = in_contact;
        self.pen_in_range = in_range;
        self.pen_used_mouse_fallback = used_mouse_fallback && (in_contact || in_range);
    }

    pub fn was_pen_in_contact(&self) -> bool {
        self.pen_in_contact
    }

    pub fn was_pen_in_range(&self) -> bool {
        self.pen_in_range
    }

    pub fn is_pen_active(&self) -> bool {
        self.pen_in_contact || self.pen_in_range
    }

    pub fn release_all(&mut self) -> Vec<PointerReleaseAction> {
        let mut actions = Vec::new();
        let mut released_left = false;
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            let bit = Self::button_bit(button);
            if (self.held_buttons_mask & bit) != 0 {
                actions.push(PointerReleaseAction::MouseButtonUp(button));
                if button == MouseButton::Left {
                    released_left = true;
                }
            }
        }
        self.held_buttons_mask = 0;

        if self.pen_in_contact || self.pen_in_range {
            if self.pen_used_mouse_fallback {
                if self.pen_in_contact && !released_left {
                    actions.push(PointerReleaseAction::FallbackPenMouseLeftUp);
                }
            } else {
                actions.push(PointerReleaseAction::SyntheticPenUp {
                    screen_x: self.pen_last_x,
                    screen_y: self.pen_last_y,
                    was_in_contact: self.pen_in_contact,
                    was_in_range: self.pen_in_range,
                });
            }
            self.pen_in_contact = false;
            self.pen_in_range = false;
            self.pen_used_mouse_fallback = false;
        }
        actions
    }
}

/// Releases all held virtual keys, mouse buttons, and synthetic pen contact/range tracked by the
/// process input state (call on session teardown and Win+L lock transitions).
pub fn release_all_held_keys() {
    #[cfg(windows)]
    {
        windows_impl::release_all_keys_win32();
    }
}

/// Switches the active keyboard chord translation policy (Windows-native vs macOS-adaptive).
pub fn set_key_translation_mode(mode: KeyTranslationMode) {
    #[cfg(windows)]
    {
        windows_impl::set_key_translation_mode_win32(mode);
    }
    #[cfg(not(windows))]
    {
        let _ = mode;
    }
}

/// Callback invoked after synthetic pointer input resolves a target screen pixel and optional
/// causal `FastInputPacket.aux` sequence number (`0` for non-fast control events).
pub type PointerMoveCallback = Arc<dyn Fn(Option<(i32, i32)>, u16) + Send + Sync + 'static>;
/// Optional callback invoked on `Win32InputWorker` immediately after each input command executes.
pub type PostSendInputCallback = Arc<dyn Fn() + Send + Sync + 'static>;

/// Resolved mouse injection mode for `PointerDelta`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PointerDeltaMode {
    /// 2D desktop mode: DPI-scaled `f64` sub-pixel accumulation + `MOUSEEVENTF_MOVE |
    /// MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` (immune to Windows `MouseSpeed=1`).
    #[default]
    DesktopAbsolute,
    /// 3D game / raw-relative mode: pure relative `MOUSEEVENTF_MOVE` (WITHOUT `MOUSEEVENTF_ABSOLUTE`
    /// or `MOUSEEVENTF_VIRTUALDESK`) with `f64` sub-pixel remainder accumulation and zero clamping.
    RelativeGame,
}

impl PointerDeltaMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DesktopAbsolute => "desktop",
            Self::RelativeGame => "relative",
        }
    }

    const fn as_u8(self) -> u8 {
        match self {
            Self::DesktopAbsolute => 0,
            Self::RelativeGame => 1,
        }
    }

    const fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::RelativeGame,
            _ => Self::DesktopAbsolute,
        }
    }
}

/// Pure classifier deciding whether `PointerDelta` injects in [`PointerDeltaMode::RelativeGame`]
/// or [`PointerDeltaMode::DesktopAbsolute`].
#[inline]
pub fn resolve_pointer_delta_mode(
    explicit_raw_relative: bool,
    os_cursor_hidden: bool,
    cursor_clipped_to_fg: bool,
) -> PointerDeltaMode {
    if explicit_raw_relative || os_cursor_hidden || cursor_clipped_to_fg {
        PointerDeltaMode::RelativeGame
    } else {
        PointerDeltaMode::DesktopAbsolute
    }
}

/// Returns `true` when Win32 `GetClipCursor` reports a non-empty clip rectangle strictly smaller
/// than `monitor_bounds` and contained inside `fg_window_rect` (3D game cursor confinement).
///
/// Both `clip_rect` and `fg_window_rect` use Win32 `RECT` `(left, top, right, bottom)` edges;
/// `monitor_bounds` uses `(left, top, width, height)`.
pub fn is_cursor_clipped_to_foreground_window(
    clip_rect: (i32, i32, i32, i32),
    fg_window_rect: (i32, i32, i32, i32),
    monitor_bounds: (i32, i32, i32, i32),
) -> bool {
    let (cl, ct, cr, cb) = clip_rect;
    let (wl, wt, wr, wb) = fg_window_rect;
    let (_, _, mw, mh) = monitor_bounds;
    if mw <= 0 || mh <= 0 {
        return false;
    }
    let clip_w = i64::from(cr) - i64::from(cl);
    let clip_h = i64::from(cb) - i64::from(ct);
    let win_w = i64::from(wr) - i64::from(wl);
    let win_h = i64::from(wb) - i64::from(wt);
    if clip_w <= 0 || clip_h <= 0 || win_w <= 0 || win_h <= 0 {
        return false;
    }
    let mon_w = i64::from(mw);
    let mon_h = i64::from(mh);
    let strictly_smaller_than_monitor =
        (clip_w < mon_w && clip_h <= mon_h) || (clip_h < mon_h && clip_w <= mon_w);
    if !strictly_smaller_than_monitor {
        return false;
    }
    // Allow 2px border tolerance for DWM invisible frame / DPI rounding around the foreground window.
    cl >= wl.saturating_sub(2)
        && ct >= wt.saturating_sub(2)
        && cr <= wr.saturating_add(2)
        && cb <= wb.saturating_add(2)
}

/// Computes the physical-pixel scale factor for 2D Desktop logical-point `PointerDelta` input
/// from `DisplayGeometrySnapshot::dpi_percent` (clamped to `[1.0, 4.0]`, defaulting to `1.0`).
#[inline]
pub fn desktop_delta_dpi_scale(geometry: Option<&crate::display::DisplayGeometrySnapshot>) -> f64 {
    let pct = geometry.map(|g| g.dpi_percent).unwrap_or(100);
    if pct == 0 {
        1.0
    } else {
        (f64::from(pct) / 100.0).clamp(1.0, 4.0)
    }
}

/// Computes capability-gated `(scale_x, scale_y)` for 2D Desktop `PointerDelta` input:
/// - `logical_delta_mode == true` (v0.8.3+ peer with `supports_display_geometry_v2: true`):
///   scales logical points by `dpi_percent / 100.0` (`[1.0, 4.0]`, fallback `1.0`).
/// - `logical_delta_mode == false` (legacy v0.8.1/v0.8.2 peer sending deltas in encoded-video
///   pixel space): scales by `(capture_rect_px.width / encoded_size.0, capture_rect_px.height / encoded_size.1)`
///   clamped to `[0.5, 4.0]` (fallback `1.0`) for exact 1.000:1 cursor tracking without `1.723x` overshoot.
#[inline]
pub fn desktop_delta_scale_xy(
    geometry: Option<&crate::display::DisplayGeometrySnapshot>,
    logical_delta_mode: bool,
) -> (f64, f64) {
    if logical_delta_mode {
        let s = desktop_delta_dpi_scale(geometry);
        return (s, s);
    }
    let Some(g) = geometry else {
        return (1.0, 1.0);
    };
    let cap_w = g.capture_rect_px.width;
    let cap_h = g.capture_rect_px.height;
    let enc_w = g.encoded_size.0;
    let enc_h = g.encoded_size.1;
    if cap_w <= 0 || cap_h <= 0 || enc_w == 0 || enc_h == 0 {
        return (1.0, 1.0);
    }
    let sx = (f64::from(cap_w) / f64::from(enc_w)).clamp(0.5, 4.0);
    let sy = (f64::from(cap_h) / f64::from(enc_h)).clamp(0.5, 4.0);
    (sx, sy)
}

/// Sub-pixel `f64` remainder accumulator for pure relative `MOUSEEVENTF_MOVE` injection in 3D games.
///
/// Preserves fractional counts across high-frequency updates so slow micro-aim never stalls at `0`
/// while emitting exact integer `(dx, dy)` counts with zero bounds clamping and zero `GetCursorPos`
/// readback dependency.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RelativeMouseAccumulator {
    rem_x: f64,
    rem_y: f64,
}

impl RelativeMouseAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.rem_x = 0.0;
        self.rem_y = 0.0;
    }

    pub fn remainder(&self) -> (f64, f64) {
        (self.rem_x, self.rem_y)
    }

    /// Accumulates `(dx, dy)` in `f64`, emitting truncated integer counts `(ix, iy)` and keeping
    /// the exact fractional remainder in `(-1.0, 1.0)` for the next sample.
    pub fn accumulate(&mut self, dx: f64, dy: f64) -> (i32, i32) {
        let sx = if dx.is_finite() {
            dx.clamp(-100_000.0, 100_000.0)
        } else {
            0.0
        };
        let sy = if dy.is_finite() {
            dy.clamp(-100_000.0, 100_000.0)
        } else {
            0.0
        };
        let total_x = self.rem_x + sx;
        let total_y = self.rem_y + sy;
        let ix = total_x.trunc();
        let iy = total_y.trunc();
        self.rem_x = total_x - ix;
        self.rem_y = total_y - iy;
        (ix as i32, iy as i32)
    }
}

/// Planned Win32 `SendInput` mouse motion emitted by [`plan_pointer_delta_dispatch`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlannedMouseMove {
    /// Sub-pixel accumulation did not cross an integer step yet; skip `SendInput`.
    None,
    /// 2D Desktop Mode: `MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`
    /// targeting physical desktop pixel `(screen_x, screen_y)`.
    DesktopAbsolute { screen_x: i32, screen_y: i32 },
    /// 3D Relative Game Mode: pure `MOUSEEVENTF_MOVE` (NO `ABSOLUTE`, NO `VIRTUALDESK`) with exact
    /// integer relative counts `(dx, dy)`.
    RelativeMove { dx: i32, dy: i32 },
}

/// Single-source-of-truth dual-mode `PointerDelta` planner (v0.8.3+ logical-delta default wrapper).
#[allow(clippy::too_many_arguments)]
pub fn plan_pointer_delta_dispatch(
    dx: f64,
    dy: f64,
    explicit_raw_relative: bool,
    os_cursor_hidden: bool,
    cursor_clipped_to_fg: bool,
    live_pos: Option<(i32, i32)>,
    monitor_bounds: (i32, i32, i32, i32),
    geometry: Option<&crate::display::DisplayGeometrySnapshot>,
    virtual_cursor: &mut VirtualCursorState,
    relative_acc: &mut RelativeMouseAccumulator,
    now: Instant,
) -> (PlannedMouseMove, Option<(i32, i32)>, PointerDeltaMode) {
    plan_pointer_delta_dispatch_with_mode(
        dx,
        dy,
        explicit_raw_relative,
        os_cursor_hidden,
        cursor_clipped_to_fg,
        live_pos,
        monitor_bounds,
        geometry,
        true,
        virtual_cursor,
        relative_acc,
        now,
    )
}

/// Capability-aware dual-mode `PointerDelta` planner shared by Windows `SendInput`/`SetCursorPos`
/// and cross-platform unit tests.
///
/// - In [`PointerDeltaMode::RelativeGame`]: resets `virtual_cursor`, accumulates `(dx, dy)` in
///   `relative_acc`, emits `PlannedMouseMove::RelativeMove { dx, dy }` (or `None` when `(0, 0)`),
///   and returns `target_px = None` so no synthetic `visible = true` cursor echo is emitted.
/// - In [`PointerDeltaMode::DesktopAbsolute`]: resets `relative_acc`, scales incoming deltas via
///   `desktop_delta_scale_xy(geometry, logical_delta_mode)`, accumulates in `virtual_cursor`, and
///   emits `PlannedMouseMove::DesktopAbsolute` when the rounded physical pixel advances.
#[allow(clippy::too_many_arguments)]
pub fn plan_pointer_delta_dispatch_with_mode(
    dx: f64,
    dy: f64,
    explicit_raw_relative: bool,
    os_cursor_hidden: bool,
    cursor_clipped_to_fg: bool,
    live_pos: Option<(i32, i32)>,
    monitor_bounds: (i32, i32, i32, i32),
    geometry: Option<&crate::display::DisplayGeometrySnapshot>,
    logical_delta_mode: bool,
    virtual_cursor: &mut VirtualCursorState,
    relative_acc: &mut RelativeMouseAccumulator,
    now: Instant,
) -> (PlannedMouseMove, Option<(i32, i32)>, PointerDeltaMode) {
    let effective_bounds = geometry
        .map(|g| g.capture_rect_px.to_tuple())
        .unwrap_or(monitor_bounds);
    let mode = resolve_pointer_delta_mode(
        explicit_raw_relative,
        os_cursor_hidden,
        cursor_clipped_to_fg,
    );
    match mode {
        PointerDeltaMode::RelativeGame => {
            virtual_cursor.reset();
            let (ix, iy) = relative_acc.accumulate(dx, dy);
            let mv = if ix != 0 || iy != 0 {
                PlannedMouseMove::RelativeMove { dx: ix, dy: iy }
            } else {
                PlannedMouseMove::None
            };
            (mv, None, PointerDeltaMode::RelativeGame)
        }
        PointerDeltaMode::DesktopAbsolute => {
            relative_acc.reset();
            let (scale_x, scale_y) = desktop_delta_scale_xy(geometry, logical_delta_mode);
            let scaled_dx = if dx.is_finite() { dx * scale_x } else { 0.0 };
            let scaled_dy = if dy.is_finite() { dy * scale_y } else { 0.0 };
            let ((nx, ny), should_send) = virtual_cursor.apply_delta_f64(
                live_pos,
                scaled_dx,
                scaled_dy,
                effective_bounds,
                now,
            );
            let mv = if should_send {
                PlannedMouseMove::DesktopAbsolute {
                    screen_x: nx,
                    screen_y: ny,
                }
            } else {
                PlannedMouseMove::None
            };
            (mv, Some((nx, ny)), PointerDeltaMode::DesktopAbsolute)
        }
    }
}

/// Per-thread `(desktop_epoch, DesktopSwitchPolicy)`-keyed input desktop attachment cache
/// eliminating 240Hz `OpenInputDesktop` / `GetUserObjectInformationW` churn on `Win32InputWorker`.
#[derive(Clone, Copy, Debug, Default)]
pub struct DesktopAttachCache {
    attached: Option<(u64, crate::lock_screen::DesktopSwitchPolicy)>,
    last_attempt: Option<Instant>,
}

impl DesktopAttachCache {
    /// Retry cadence when a previous attachment attempt failed.
    pub const RETRY_INTERVAL: Duration = Duration::from_millis(250);
    /// Re-verification interval when no `DesktopCoordinator` epoch (`0`) is wired.
    pub const EPOCH_ZERO_TTL: Duration = Duration::from_millis(1_000);

    pub const fn new() -> Self {
        Self {
            attached: None,
            last_attempt: None,
        }
    }

    /// Returns `true` when the thread is already attached for `(current_epoch, AnyActiveInput)`.
    pub fn is_attached_for(&self, current_epoch: u64, now: Instant) -> bool {
        self.is_attached_for_policy(
            current_epoch,
            crate::lock_screen::DesktopSwitchPolicy::AnyActiveInput,
            now,
        )
    }

    /// Returns `true` when the thread is already attached for `(current_epoch, policy)`.
    pub fn is_attached_for_policy(
        &self,
        current_epoch: u64,
        policy: crate::lock_screen::DesktopSwitchPolicy,
        now: Instant,
    ) -> bool {
        if current_epoch != 0 {
            self.attached == Some((current_epoch, policy))
        } else {
            self.attached == Some((0, policy))
                && self
                    .last_attempt
                    .is_some_and(|t| now.saturating_duration_since(t) < Self::EPOCH_ZERO_TTL)
        }
    }

    /// Returns `true` when the thread should attempt desktop attachment for `current_epoch`.
    pub fn should_attempt(&self, current_epoch: u64, now: Instant) -> bool {
        self.should_attempt_for_policy(
            current_epoch,
            crate::lock_screen::DesktopSwitchPolicy::AnyActiveInput,
            now,
        )
    }

    /// Returns `true` when the thread should attempt desktop attachment for `(current_epoch, policy)`.
    pub fn should_attempt_for_policy(
        &self,
        current_epoch: u64,
        policy: crate::lock_screen::DesktopSwitchPolicy,
        now: Instant,
    ) -> bool {
        if self.is_attached_for_policy(current_epoch, policy, now) {
            return false;
        }
        match self.last_attempt {
            None => true,
            Some(prev) => {
                // Immediately re-attach on epoch or policy transition; throttle retries after a failure.
                self.attached.is_some()
                    || now.saturating_duration_since(prev) >= Self::RETRY_INTERVAL
            }
        }
    }

    pub fn record_result(&mut self, current_epoch: u64, succeeded: bool, now: Instant) {
        self.record_result_for_policy(
            current_epoch,
            crate::lock_screen::DesktopSwitchPolicy::AnyActiveInput,
            succeeded,
            now,
        );
    }

    pub fn record_result_for_policy(
        &mut self,
        current_epoch: u64,
        policy: crate::lock_screen::DesktopSwitchPolicy,
        succeeded: bool,
        now: Instant,
    ) {
        self.last_attempt = Some(now);
        if succeeded {
            self.attached = Some((current_epoch, policy));
        } else {
            self.attached = None;
        }
    }

    pub fn invalidate(&mut self) {
        self.attached = None;
    }
}

/// Snapshot of runtime Win32 input telemetry counters for diagnostics and tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputTelemetrySnapshot {
    pub mode: PointerDeltaMode,
    pub dpi_pct: u32,
    pub uipi_drops: u64,
    pub focus_drops: u64,
    pub cum_recovered: u64,
    pub last_send_input_error: u32,
}

struct InputTelemetryState {
    mode: AtomicU8,
    dpi_pct: AtomicU32,
    uipi_drops: AtomicU64,
    focus_drops: AtomicU64,
    cum_recovered: AtomicU64,
    last_send_input_error: AtomicU32,
    last_log_at: Mutex<Option<Instant>>,
}

impl InputTelemetryState {
    fn new() -> Self {
        Self {
            mode: AtomicU8::new(PointerDeltaMode::DesktopAbsolute.as_u8()),
            dpi_pct: AtomicU32::new(100),
            uipi_drops: AtomicU64::new(0),
            focus_drops: AtomicU64::new(0),
            cum_recovered: AtomicU64::new(0),
            last_send_input_error: AtomicU32::new(0),
            last_log_at: Mutex::new(None),
        }
    }

    fn snapshot(&self) -> InputTelemetrySnapshot {
        InputTelemetrySnapshot {
            mode: PointerDeltaMode::from_u8(self.mode.load(Ordering::Relaxed)),
            dpi_pct: self.dpi_pct.load(Ordering::Relaxed),
            uipi_drops: self.uipi_drops.load(Ordering::Relaxed),
            focus_drops: self.focus_drops.load(Ordering::Relaxed),
            cum_recovered: self.cum_recovered.load(Ordering::Relaxed),
            last_send_input_error: self.last_send_input_error.load(Ordering::Relaxed),
        }
    }

    fn maybe_log_summary(&self, force: bool) {
        let now = Instant::now();
        let should_log = if let Ok(mut last) = self.last_log_at.lock() {
            let due = match *last {
                None => true,
                Some(prev) => now.saturating_duration_since(prev) >= Duration::from_secs(5),
            };
            if force || due {
                *last = Some(now);
                true
            } else {
                false
            }
        } else {
            false
        };
        if should_log {
            let snap = self.snapshot();
            tracing::info!(
                "[vela-win-input] mode={} dpi_pct={} uipi_drops={} focus_drops={} cum_recovered={} last_err={}",
                snap.mode.as_str(),
                snap.dpi_pct,
                snap.uipi_drops,
                snap.focus_drops,
                snap.cum_recovered,
                snap.last_send_input_error,
            );
        }
    }
}

static INPUT_TELEMETRY: OnceLock<InputTelemetryState> = OnceLock::new();

fn input_telemetry() -> &'static InputTelemetryState {
    INPUT_TELEMETRY.get_or_init(InputTelemetryState::new)
}

/// Returns a lock-free snapshot of Win32 input diagnostics (`mode`, `dpi_pct`, `uipi_drops`,
/// `focus_drops`, `cum_recovered`, `last_send_input_error`).
pub fn input_telemetry_snapshot() -> InputTelemetrySnapshot {
    input_telemetry().snapshot()
}

/// Records an active `PointerDeltaMode` & display DPI percentage, logging mode transitions and
/// rate-limited 5s summaries.
pub fn record_pointer_delta_telemetry(mode: PointerDeltaMode, dpi_pct: u32) {
    let tel = input_telemetry();
    let prev_mode = tel.mode.swap(mode.as_u8(), Ordering::Relaxed);
    let clean_dpi = if dpi_pct == 0 { 100 } else { dpi_pct };
    tel.dpi_pct.store(clean_dpi, Ordering::Relaxed);
    tel.maybe_log_summary(prev_mode != mode.as_u8());
}

/// Records a `FocusDecision::RequireBorrow` drop and emits rate-limited telemetry.
pub fn record_input_focus_drop() {
    let tel = input_telemetry();
    let total = tel.focus_drops.fetch_add(1, Ordering::Relaxed) + 1;
    tel.maybe_log_summary(total == 1);
}

/// Records lost `0x15` `PointerDelta` datagrams recovered via cumulative totals.
pub fn record_input_cum_recovered(packets: u64) {
    if packets == 0 {
        return;
    }
    let tel = input_telemetry();
    let prev = tel.cum_recovered.fetch_add(packets, Ordering::Relaxed);
    tel.maybe_log_summary(prev == 0);
}

/// Records a Win32 `SendInput(...) == 0` failure (typically UIPI elevation mismatch or desktop
/// switch) with its `GetLastError()` code and emits a rate-limited warning.
pub fn record_send_input_uipi_drop(expected_inputs: usize, win32_err: u32) {
    let tel = input_telemetry();
    let total = tel.uipi_drops.fetch_add(1, Ordering::Relaxed) + 1;
    tel.last_send_input_error
        .store(win32_err, Ordering::Relaxed);
    if total == 1 || total == 10 || total.is_multiple_of(128) {
        let snap = tel.snapshot();
        tracing::warn!(
            "[vela-win-input] SendInput returned 0 (expected={}, win32_err={}, mode={}, dpi_pct={}, uipi_drops={}, focus_drops={}, cum_recovered={})",
            expected_inputs,
            win32_err,
            snap.mode.as_str(),
            snap.dpi_pct,
            snap.uipi_drops,
            snap.focus_drops,
            snap.cum_recovered,
        );
    }
    tel.maybe_log_summary(false);
}

/// Maximum queued non-coalescible items before bounded backpressure activates on `Win32InputWorker`.
pub const INPUT_WORKER_MAX_QUEUE_ITEMS: usize = 512;
/// Delay after a transient terminal clipboard paste before restoring the previous clipboard
/// snapshot (if no external copy occurred in the meantime).
pub const TRANSIENT_CLIPBOARD_RESTORE_DELAY: Duration = Duration::from_millis(180);
/// Maximum queued clipboard commands on the dedicated reusable `"vela-win-clipboard"` thread.
pub const CLIPBOARD_WORKER_MAX_QUEUE_ITEMS: usize = 64;

/// Backend operations for [`ClipboardWorker`] (Win32 clipboard in production, mockable in tests).
trait ClipboardBackend: Send + 'static {
    type Snapshot: Send + 'static;

    fn set_desktop_epoch(&self, _epoch: u64) {}
    fn write_text(&self, text: &str);
    fn write_image(&self, mime: &str, bytes: &[u8]);
    fn current_seq(&self) -> u32;
    fn swap_transient_text(&self, text: &str) -> Option<(Self::Snapshot, u32)>;
    fn send_paste_chord(&self, shortcut: TerminalPasteShortcut);
    fn restore_snapshot(&self, snapshot: &Self::Snapshot);
}

struct DefaultClipboardBackend;

#[cfg(windows)]
impl ClipboardBackend for DefaultClipboardBackend {
    type Snapshot = windows_impl::SavedClipboardSnapshot;

    fn set_desktop_epoch(&self, epoch: u64) {
        windows_impl::set_thread_desktop_context(
            epoch,
            crate::lock_screen::DesktopSwitchPolicy::DefaultOnly,
        );
    }

    fn write_text(&self, text: &str) {
        if let Err(err) = crate::clipboard::write_clipboard_text_transient(text) {
            tracing::warn!("write_clipboard_text_transient failed: {err:#}");
        }
    }

    fn write_image(&self, mime: &str, bytes: &[u8]) {
        if let Err(err) = crate::clipboard::write_clipboard_image_transient(mime, bytes) {
            tracing::warn!("write_clipboard_image_transient failed: {err:#}");
        }
    }

    fn current_seq(&self) -> u32 {
        windows_impl::clipboard_sequence_number()
    }

    fn swap_transient_text(&self, text: &str) -> Option<(Self::Snapshot, u32)> {
        windows_impl::swap_clipboard_with_transient_text(text)
    }

    fn send_paste_chord(&self, shortcut: TerminalPasteShortcut) {
        windows_impl::send_paste_chord_win32(shortcut);
    }

    fn restore_snapshot(&self, snapshot: &Self::Snapshot) {
        windows_impl::restore_clipboard_snapshot(snapshot);
    }
}

#[cfg(not(windows))]
impl ClipboardBackend for DefaultClipboardBackend {
    type Snapshot = ();

    fn write_text(&self, text: &str) {
        if let Err(err) = crate::clipboard::write_clipboard_text_transient(text) {
            tracing::warn!("write_clipboard_text_transient failed: {err:#}");
        }
    }

    fn write_image(&self, mime: &str, bytes: &[u8]) {
        if let Err(err) = crate::clipboard::write_clipboard_image_transient(mime, bytes) {
            tracing::warn!("write_clipboard_image_transient failed: {err:#}");
        }
    }

    fn current_seq(&self) -> u32 {
        0
    }

    fn swap_transient_text(&self, _text: &str) -> Option<(Self::Snapshot, u32)> {
        None
    }

    fn send_paste_chord(&self, _shortcut: TerminalPasteShortcut) {}

    fn restore_snapshot(&self, _snapshot: &Self::Snapshot) {}
}

enum ClipboardWorkerCmd {
    WriteText(String),
    WriteImage {
        mime: String,
        bytes: Vec<u8>,
    },
    SetFocusArbitrator(Option<Arc<FocusArbitrator>>),
    #[cfg_attr(not(windows), allow(dead_code))]
    TransientPaste {
        text: String,
        shortcut: TerminalPasteShortcut,
        desktop_epoch: Option<u64>,
    },
}

struct ClipboardWorkerQueue {
    items: std::collections::VecDeque<ClipboardWorkerCmd>,
    max_items: usize,
    closed: bool,
}

impl ClipboardWorkerQueue {
    fn new(max_items: usize) -> Self {
        Self {
            items: std::collections::VecDeque::with_capacity(max_items.min(16)),
            max_items: max_items.max(4),
            closed: false,
        }
    }

    fn push(&mut self, cmd: ClipboardWorkerCmd) -> bool {
        if self.closed {
            return false;
        }
        if let ClipboardWorkerCmd::WriteText(new_text) = cmd {
            if let Some(ClipboardWorkerCmd::WriteText(prev)) = self.items.back_mut() {
                *prev = new_text;
                return true;
            }
            if self.items.len() >= self.max_items {
                let _ = self.items.pop_front();
            }
            self.items
                .push_back(ClipboardWorkerCmd::WriteText(new_text));
            return true;
        }
        if self.items.len() >= self.max_items {
            let _ = self.items.pop_front();
        }
        self.items.push_back(cmd);
        true
    }
}

struct PendingClipboardRestore<S> {
    snapshot: S,
    expected_seq: u32,
    restore_at: Instant,
}

/// Dedicated reusable `"vela-win-clipboard"` OS worker thread isolating blocking clipboard open
/// retries (`<=24ms`), transient paste chord sleeps (`16ms`), and delayed 180ms clipboard
/// restoration off `vela-win-input` (zero per-paste thread spawns).
struct ClipboardWorker {
    queue: Arc<(Mutex<ClipboardWorkerQueue>, std::sync::Condvar)>,
    join_handle: Mutex<Option<JoinHandle<()>>>,
}

impl ClipboardWorker {
    fn spawn_with_epoch(active_desktop_epoch: Arc<AtomicU64>) -> Self {
        Self::spawn_with_backend(
            DefaultClipboardBackend,
            active_desktop_epoch,
            TRANSIENT_CLIPBOARD_RESTORE_DELAY,
        )
    }

    fn spawn_with_backend<B: ClipboardBackend>(
        backend: B,
        active_desktop_epoch: Arc<AtomicU64>,
        restore_delay: Duration,
    ) -> Self {
        let queue = Arc::new((
            Mutex::new(ClipboardWorkerQueue::new(CLIPBOARD_WORKER_MAX_QUEUE_ITEMS)),
            std::sync::Condvar::new(),
        ));
        let queue_bg = Arc::clone(&queue);
        let epoch_bg = Arc::clone(&active_desktop_epoch);

        let handle = std::thread::Builder::new()
            .name("vela-win-clipboard".to_string())
            .spawn(move || {
                let mut pending_restore: Option<PendingClipboardRestore<B::Snapshot>> = None;
                let mut focus_arbitrator: Option<Arc<FocusArbitrator>> = None;
                let epoch_matches = |cmd_epoch: Option<u64>| -> bool {
                    match cmd_epoch {
                        None => true,
                        Some(expected) => {
                            let cur = epoch_bg.load(Ordering::Acquire);
                            cur == 0 || cur == expected
                        }
                    }
                };
                loop {
                    let next_cmd = {
                        let (lock, cv) = &*queue_bg;
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(cmd) = guard.items.pop_front() {
                                break Some(cmd);
                            }
                            if guard.closed {
                                break None;
                            }
                            if let Some(ref restore) = pending_restore {
                                let wait_for =
                                    restore.restore_at.saturating_duration_since(Instant::now());
                                if wait_for.is_zero() {
                                    break None;
                                }
                                let (g, _) = cv
                                    .wait_timeout_while(guard, wait_for, |q| {
                                        q.items.is_empty() && !q.closed
                                    })
                                    .unwrap_or_else(|e| e.into_inner());
                                guard = g;
                            } else {
                                guard = cv
                                    .wait_while(guard, |q| q.items.is_empty() && !q.closed)
                                    .unwrap_or_else(|e| e.into_inner());
                            }
                        }
                    };

                    backend.set_desktop_epoch(epoch_bg.load(Ordering::Acquire));

                    match next_cmd {
                        Some(ClipboardWorkerCmd::WriteText(text)) => {
                            // Explicit remote clipboard sync supersedes any pending pre-paste snapshot.
                            pending_restore = None;
                            backend.write_text(&text);
                        }
                        Some(ClipboardWorkerCmd::WriteImage { mime, bytes }) => {
                            pending_restore = None;
                            backend.write_image(&mime, &bytes);
                        }
                        Some(ClipboardWorkerCmd::SetFocusArbitrator(arb)) => {
                            focus_arbitrator = arb;
                        }
                        Some(ClipboardWorkerCmd::TransientPaste {
                            text,
                            shortcut,
                            desktop_epoch,
                        }) => {
                            if !epoch_matches(desktop_epoch) {
                                continue;
                            }
                            let preserved = pending_restore.take().filter(|prev| {
                                should_restore_clipboard_seq(
                                    backend.current_seq(),
                                    prev.expected_seq,
                                )
                            });
                            let Some((fresh_snapshot, new_seq)) =
                                backend.swap_transient_text(&text)
                            else {
                                tracing::warn!(
                                    "transient terminal paste skipped: atomic clipboard swap failed (refusing raw newline execution)"
                                );
                                pending_restore = preserved;
                                continue;
                            };
                            {
                                let _send_guard = focus_arbitrator
                                    .as_deref()
                                    .map(FocusArbitrator::remote_send_guard);
                                backend.send_paste_chord(shortcut);
                            }
                            let snapshot = preserved
                                .map(|prev| prev.snapshot)
                                .unwrap_or(fresh_snapshot);
                            pending_restore = Some(PendingClipboardRestore {
                                snapshot,
                                expected_seq: new_seq,
                                restore_at: Instant::now() + restore_delay,
                            });
                        }
                        None => {
                            let is_closed = {
                                let (lock, _) = &*queue_bg;
                                lock.lock().unwrap_or_else(|e| e.into_inner()).closed
                            };
                            if is_closed {
                                // Restore any armed transient clipboard immediately before exiting.
                                if let Some(restore) = pending_restore.take()
                                    && should_restore_clipboard_seq(
                                        backend.current_seq(),
                                        restore.expected_seq,
                                    )
                                {
                                    backend.restore_snapshot(&restore.snapshot);
                                }
                                break;
                            }
                            if let Some(restore) = pending_restore.take() {
                                if Instant::now() >= restore.restore_at {
                                    if should_restore_clipboard_seq(
                                        backend.current_seq(),
                                        restore.expected_seq,
                                    ) {
                                        backend.restore_snapshot(&restore.snapshot);
                                    }
                                } else {
                                    pending_restore = Some(restore);
                                }
                            }
                        }
                    }
                }
            })
            .ok();

        Self {
            queue,
            join_handle: Mutex::new(handle),
        }
    }

    fn enqueue(&self, cmd: ClipboardWorkerCmd) {
        let (lock, cv) = &*self.queue;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let pushed = guard.push(cmd);
        drop(guard);
        if pushed {
            cv.notify_one();
        }
    }

    fn send_text(&self, text: String) {
        self.enqueue(ClipboardWorkerCmd::WriteText(text));
    }

    fn send_image(&self, mime: String, bytes: Vec<u8>) {
        self.enqueue(ClipboardWorkerCmd::WriteImage { mime, bytes });
    }

    fn set_focus_arbitrator(&self, arbitrator: Option<Arc<FocusArbitrator>>) {
        self.enqueue(ClipboardWorkerCmd::SetFocusArbitrator(arbitrator));
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn send_transient_paste(
        &self,
        text: String,
        shortcut: TerminalPasteShortcut,
        desktop_epoch: Option<u64>,
    ) {
        self.enqueue(ClipboardWorkerCmd::TransientPaste {
            text,
            shortcut,
            desktop_epoch,
        });
    }

    fn shutdown(&self) {
        {
            let (lock, cv) = &*self.queue;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.closed = true;
            cv.notify_all();
        }
        if let Ok(mut guard) = self.join_handle.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for ClipboardWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(windows)]
fn global_clipboard_worker() -> &'static ClipboardWorker {
    static WORKER: OnceLock<ClipboardWorker> = OnceLock::new();
    WORKER.get_or_init(|| ClipboardWorker::spawn_with_epoch(Arc::new(AtomicU64::new(0))))
}

/// Observable queue health & coalescing counters for [`Win32InputWorker`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputWorkerQueueStats {
    pub depth: usize,
    pub max_depth: usize,
    pub coalesced_pointer_moves: u64,
    pub coalesced_pointer_deltas: u64,
    pub coalesced_scrolls: u64,
    pub dropped_overflow: u64,
}

enum InputWorkerCmd {
    Input {
        event: InputEvent,
        monitor_bounds: (i32, i32, i32, i32),
        geometry: Option<Arc<crate::display::DisplayGeometrySnapshot>>,
        desktop_epoch: Option<u64>,
        desktop_policy: crate::lock_screen::DesktopSwitchPolicy,
    },
    FastInput {
        pkt: FastInputPacket,
        monitor_bounds: (i32, i32, i32, i32),
        geometry: Option<Arc<crate::display::DisplayGeometrySnapshot>>,
        desktop_epoch: Option<u64>,
        desktop_policy: crate::lock_screen::DesktopSwitchPolicy,
    },
    CoalescedDelta {
        dx: f64,
        dy: f64,
        aux: u16,
        raw_relative: bool,
        is_fast: bool,
        monitor_bounds: (i32, i32, i32, i32),
        geometry: Option<Arc<crate::display::DisplayGeometrySnapshot>>,
        desktop_epoch: Option<u64>,
        desktop_policy: crate::lock_screen::DesktopSwitchPolicy,
    },
    CoalescedScroll {
        x_norm: f32,
        y_norm: f32,
        dx: f64,
        dy: f64,
        aux: u16,
        is_fast: bool,
        monitor_bounds: (i32, i32, i32, i32),
        geometry: Option<Arc<crate::display::DisplayGeometrySnapshot>>,
        desktop_epoch: Option<u64>,
        desktop_policy: crate::lock_screen::DesktopSwitchPolicy,
    },
    SwitchSpace {
        direction: i8,
        desktop_epoch: Option<u64>,
        desktop_policy: crate::lock_screen::DesktopSwitchPolicy,
    },
    PinchZoom {
        scale_delta: f32,
        desktop_epoch: Option<u64>,
        desktop_policy: crate::lock_screen::DesktopSwitchPolicy,
    },
    SetPointerMoveCallback(Option<PointerMoveCallback>),
    SetOsCursorHiddenFlag(Option<Arc<AtomicBool>>),
    SetRelativeModeFlag(Option<Arc<AtomicBool>>),
    SetFocusArbitrator(Option<Arc<FocusArbitrator>>),
    SetPostSendCallback(Option<PostSendInputCallback>),
    ResetVirtualCursor,
    #[allow(dead_code)]
    ClipboardText(String),
    #[allow(dead_code)]
    ClipboardImage {
        mime: String,
        bytes: Vec<u8>,
    },
    SetKeyTranslationMode(KeyTranslationMode),
    ReleaseAllKeys,
    Shutdown,
}

fn same_input_geometry(
    a: &Option<Arc<crate::display::DisplayGeometrySnapshot>>,
    b: &Option<Arc<crate::display::DisplayGeometrySnapshot>>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => Arc::ptr_eq(x, y),
        _ => false,
    }
}

fn is_low_priority_clipboard_cmd(cmd: &InputWorkerCmd) -> bool {
    matches!(
        cmd,
        InputWorkerCmd::ClipboardText(_) | InputWorkerCmd::ClipboardImage { .. }
    )
}

fn is_critical_input_cmd(cmd: &InputWorkerCmd) -> bool {
    matches!(
        cmd,
        InputWorkerCmd::ReleaseAllKeys
            | InputWorkerCmd::Shutdown
            | InputWorkerCmd::ResetVirtualCursor
            | InputWorkerCmd::SetPointerMoveCallback(_)
            | InputWorkerCmd::SetOsCursorHiddenFlag(_)
            | InputWorkerCmd::SetRelativeModeFlag(_)
            | InputWorkerCmd::SetFocusArbitrator(_)
            | InputWorkerCmd::SetPostSendCallback(_)
            | InputWorkerCmd::SetKeyTranslationMode(_)
            | InputWorkerCmd::Input {
                event: InputEvent::PointerButton { down: false, .. }
                    | InputEvent::Key { down: false, .. },
                ..
            }
    )
}

struct BoundedInputQueue {
    items: std::collections::VecDeque<InputWorkerCmd>,
    max_items: usize,
    stats: InputWorkerQueueStats,
    closed: bool,
}

impl BoundedInputQueue {
    fn new(max_items: usize) -> Self {
        Self {
            items: std::collections::VecDeque::with_capacity(max_items.min(64)),
            max_items: max_items.max(16),
            stats: InputWorkerQueueStats::default(),
            closed: false,
        }
    }

    fn normalize_cmd(cmd: InputWorkerCmd) -> InputWorkerCmd {
        match cmd {
            InputWorkerCmd::Input {
                event: InputEvent::PointerDelta { dx, dy },
                monitor_bounds,
                geometry,
                desktop_epoch,
                desktop_policy,
            } => InputWorkerCmd::CoalescedDelta {
                dx: f64::from(dx),
                dy: f64::from(dy),
                aux: 0,
                raw_relative: false,
                is_fast: false,
                monitor_bounds,
                geometry,
                desktop_epoch,
                desktop_policy,
            },
            InputWorkerCmd::FastInput {
                pkt,
                monitor_bounds,
                geometry,
                desktop_epoch,
                desktop_policy,
            } if matches!(pkt.op_kind(), Ok(FastInputOp::PointerDelta)) => {
                InputWorkerCmd::CoalescedDelta {
                    dx: f64::from(pkt.f0),
                    dy: f64::from(pkt.f1),
                    aux: pkt.aux,
                    raw_relative: (pkt.flags & POINTER_DELTA_FLAG_RAW_RELATIVE) != 0,
                    is_fast: true,
                    monitor_bounds,
                    geometry,
                    desktop_epoch,
                    desktop_policy,
                }
            }
            InputWorkerCmd::Input {
                event:
                    InputEvent::Scroll {
                        x_norm,
                        y_norm,
                        dx,
                        dy,
                        phase: ScrollPhase::Changed,
                    },
                monitor_bounds,
                geometry,
                desktop_epoch,
                desktop_policy,
            } => InputWorkerCmd::CoalescedScroll {
                x_norm,
                y_norm,
                dx: f64::from(dx),
                dy: f64::from(dy),
                aux: 0,
                is_fast: false,
                monitor_bounds,
                geometry,
                desktop_epoch,
                desktop_policy,
            },
            InputWorkerCmd::FastInput {
                pkt,
                monitor_bounds,
                geometry,
                desktop_epoch,
                desktop_policy,
            } if matches!(pkt.op_kind(), Ok(FastInputOp::Scroll)) => {
                InputWorkerCmd::CoalescedScroll {
                    x_norm: pkt.f0,
                    y_norm: pkt.f1,
                    dx: f64::from(pkt.f2),
                    dy: f64::from(pkt.f3),
                    aux: pkt.aux,
                    is_fast: true,
                    monitor_bounds,
                    geometry,
                    desktop_epoch,
                    desktop_policy,
                }
            }
            other => other,
        }
    }

    fn try_coalesce_tail(&mut self, incoming: &InputWorkerCmd) -> bool {
        let Some(tail) = self.items.back_mut() else {
            return false;
        };
        match (tail, incoming) {
            (
                InputWorkerCmd::Input {
                    event:
                        InputEvent::PointerMove {
                            x_norm: tx,
                            y_norm: ty,
                        },
                    monitor_bounds: tb,
                    geometry: tg,
                    desktop_epoch: te,
                    desktop_policy: tpol,
                },
                InputWorkerCmd::Input {
                    event:
                        InputEvent::PointerMove {
                            x_norm: nx,
                            y_norm: ny,
                        },
                    monitor_bounds: nb,
                    geometry: ng,
                    desktop_epoch: ne,
                    desktop_policy: npol,
                },
            ) if tb == nb && te == ne && tpol == npol && same_input_geometry(tg, ng) => {
                *tx = *nx;
                *ty = *ny;
                self.stats.coalesced_pointer_moves =
                    self.stats.coalesced_pointer_moves.saturating_add(1);
                true
            }
            (
                InputWorkerCmd::FastInput {
                    pkt: tp,
                    monitor_bounds: tb,
                    geometry: tg,
                    desktop_epoch: te,
                    desktop_policy: tpol,
                },
                InputWorkerCmd::FastInput {
                    pkt: np,
                    monitor_bounds: nb,
                    geometry: ng,
                    desktop_epoch: ne,
                    desktop_policy: npol,
                },
            ) if matches!(tp.op_kind(), Ok(FastInputOp::PointerMove))
                && matches!(np.op_kind(), Ok(FastInputOp::PointerMove))
                && tb == nb
                && te == ne
                && tpol == npol
                && same_input_geometry(tg, ng) =>
            {
                *tp = *np;
                self.stats.coalesced_pointer_moves =
                    self.stats.coalesced_pointer_moves.saturating_add(1);
                true
            }
            (
                InputWorkerCmd::CoalescedDelta {
                    dx: tdx,
                    dy: tdy,
                    aux: taux,
                    raw_relative: traw,
                    is_fast: tfast,
                    monitor_bounds: tb,
                    geometry: tg,
                    desktop_epoch: te,
                    desktop_policy: tpol,
                },
                InputWorkerCmd::CoalescedDelta {
                    dx: ndx,
                    dy: ndy,
                    aux: naux,
                    raw_relative: nraw,
                    is_fast: nfast,
                    monitor_bounds: nb,
                    geometry: ng,
                    desktop_epoch: ne,
                    desktop_policy: npol,
                },
            ) if traw == nraw
                && tb == nb
                && te == ne
                && tpol == npol
                && same_input_geometry(tg, ng) =>
            {
                if ndx.is_finite() {
                    *tdx += *ndx;
                }
                if ndy.is_finite() {
                    *tdy += *ndy;
                }
                if *nfast {
                    *tfast = true;
                    *taux = *naux;
                }
                self.stats.coalesced_pointer_deltas =
                    self.stats.coalesced_pointer_deltas.saturating_add(1);
                true
            }
            (
                InputWorkerCmd::CoalescedScroll {
                    x_norm: tx,
                    y_norm: ty,
                    dx: tdx,
                    dy: tdy,
                    aux: taux,
                    is_fast: tfast,
                    monitor_bounds: tb,
                    geometry: tg,
                    desktop_epoch: te,
                    desktop_policy: tpol,
                },
                InputWorkerCmd::CoalescedScroll {
                    x_norm: nx,
                    y_norm: ny,
                    dx: ndx,
                    dy: ndy,
                    aux: naux,
                    is_fast: nfast,
                    monitor_bounds: nb,
                    geometry: ng,
                    desktop_epoch: ne,
                    desktop_policy: npol,
                },
            ) if tb == nb && te == ne && tpol == npol && same_input_geometry(tg, ng) => {
                *tx = *nx;
                *ty = *ny;
                if ndx.is_finite() {
                    *tdx += *ndx;
                }
                if ndy.is_finite() {
                    *tdy += *ndy;
                }
                if *nfast {
                    *tfast = true;
                    *taux = *naux;
                }
                self.stats.coalesced_scrolls = self.stats.coalesced_scrolls.saturating_add(1);
                true
            }
            _ => false,
        }
    }

    fn push(&mut self, raw_cmd: InputWorkerCmd) -> bool {
        if self.closed {
            return false;
        }
        let cmd = Self::normalize_cmd(raw_cmd);
        if self.try_coalesce_tail(&cmd) {
            return true;
        }
        if self.items.len() >= self.max_items {
            if is_critical_input_cmd(&cmd) {
                if let Some(pos) = self.items.iter().position(is_low_priority_clipboard_cmd) {
                    self.items.remove(pos);
                    self.stats.dropped_overflow = self.stats.dropped_overflow.saturating_add(1);
                }
                // Always preserve ReleaseAllKeys, Shutdown, key-up, and button-up edges.
            } else if is_low_priority_clipboard_cmd(&cmd) {
                self.stats.dropped_overflow = self.stats.dropped_overflow.saturating_add(1);
                self.stats.depth = self.items.len();
                return false;
            } else if let Some(pos) = self.items.iter().position(is_low_priority_clipboard_cmd) {
                self.items.remove(pos);
                self.stats.dropped_overflow = self.stats.dropped_overflow.saturating_add(1);
            } else {
                self.stats.dropped_overflow = self.stats.dropped_overflow.saturating_add(1);
                self.stats.depth = self.items.len();
                return false;
            }
        }
        self.items.push_back(cmd);
        self.stats.depth = self.items.len();
        self.stats.max_depth = self.stats.max_depth.max(self.stats.depth);
        true
    }

    fn pop(&mut self) -> Option<InputWorkerCmd> {
        let cmd = self.items.pop_front();
        self.stats.depth = self.items.len();
        cmd
    }
}

/// Dedicated OS worker thread isolating all blocking Win32 `SendInput`, `SetThreadDesktop`, and
/// clipboard calls off Tokio runtime worker threads. Joins cleanly on drop.
///
/// Uses a bounded, observable queue with equivalence coalescing:
/// - Absolute `PointerMove` keeps only the latest value within the tail run.
/// - Relative `PointerDelta` and `Scroll` (`Changed`) accumulate losslessly in `f64` within the
///   tail run (preserving PR #49's subpixel `VirtualCursorState` and PR #48's `DisplayGeometrySnapshot`).
/// - Keyboard, mouse-button, stylus, gamepad edges, and `ReleaseAllKeys` are strict barriers and
///   never coalesce or reorder across each other.
pub struct Win32InputWorker {
    queue: Arc<(Mutex<BoundedInputQueue>, std::sync::Condvar)>,
    clipboard_worker: Arc<ClipboardWorker>,
    active_desktop_epoch: Arc<std::sync::atomic::AtomicU64>,
    logical_delta_mode: Arc<AtomicBool>,
    join_handle: Mutex<Option<JoinHandle<()>>>,
}

impl Win32InputWorker {
    /// Spawns the dedicated `"vela-win-input"` OS worker thread.
    pub fn spawn() -> Self {
        Self::spawn_with_epoch(Arc::new(std::sync::atomic::AtomicU64::new(0)))
    }

    /// Spawns the dedicated `"vela-win-input"` OS worker thread fenced by `active_desktop_epoch`.
    pub fn spawn_with_epoch(active_desktop_epoch: Arc<std::sync::atomic::AtomicU64>) -> Self {
        let queue = Arc::new((
            Mutex::new(BoundedInputQueue::new(INPUT_WORKER_MAX_QUEUE_ITEMS)),
            std::sync::Condvar::new(),
        ));
        let clipboard_worker = Arc::new(ClipboardWorker::spawn_with_epoch(Arc::clone(
            &active_desktop_epoch,
        )));
        let logical_delta_mode = Arc::new(AtomicBool::new(false));
        let queue_bg = Arc::clone(&queue);
        let clipboard_bg = Arc::clone(&clipboard_worker);
        let epoch_bg = Arc::clone(&active_desktop_epoch);
        let logical_bg = Arc::clone(&logical_delta_mode);

        let handle = std::thread::Builder::new()
            .name("vela-win-input".to_string())
            .spawn(move || {
                let mut pointer_cb: Option<PointerMoveCallback> = None;
                let mut os_cursor_hidden_flag: Option<Arc<AtomicBool>> = None;
                let mut relative_mode_flag: Option<Arc<AtomicBool>> = None;
                let mut focus_arbitrator: Option<Arc<FocusArbitrator>> = None;
                let mut post_send_cb: Option<PostSendInputCallback> = None;
                let mut virtual_cursor = VirtualCursorState::new();
                let mut relative_acc = RelativeMouseAccumulator::new();
                let mut last_delta_mode = PointerDeltaMode::DesktopAbsolute;
                let epoch_matches = |cmd_epoch: Option<u64>| -> bool {
                    match cmd_epoch {
                        None => true,
                        Some(expected) => {
                            let cur = epoch_bg.load(Ordering::Acquire);
                            cur == 0 || cur == expected
                        }
                    }
                };
                loop {
                    let cmd = {
                        let (lock, cv) = &*queue_bg;
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(item) = guard.pop() {
                                break item;
                            }
                            if guard.closed {
                                break InputWorkerCmd::Shutdown;
                            }
                            guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    #[cfg(windows)]
                    windows_impl::set_thread_desktop_context(
                        epoch_bg.load(Ordering::Acquire),
                        crate::lock_screen::DesktopSwitchPolicy::AnyActiveInput,
                    );
                    match cmd {
                        InputWorkerCmd::Input {
                            event,
                            monitor_bounds,
                            geometry,
                            desktop_epoch,
                            desktop_policy,
                        } => {
                            if !epoch_matches(desktop_epoch) {
                                continue;
                            }
                            #[cfg(windows)]
                            windows_impl::set_thread_desktop_context(
                                epoch_bg.load(Ordering::Acquire),
                                desktop_policy,
                            );
                            let _ = desktop_policy;
                            if matches!(
                                event,
                                InputEvent::PointerMove { .. }
                                    | InputEvent::SemanticTap { .. }
                                    | InputEvent::ConfirmFocusBorrow { .. }
                            ) {
                                relative_acc.reset();
                                last_delta_mode = PointerDeltaMode::DesktopAbsolute;
                                if let Some(ref rel_flag) = relative_mode_flag {
                                    rel_flag.store(false, Ordering::Relaxed);
                                }
                                #[cfg(windows)]
                                windows_impl::set_relative_mode_active_win32(false);
                            }
                            let _send_guard = focus_arbitrator
                                .as_deref()
                                .map(FocusArbitrator::remote_send_guard);
                            #[cfg(windows)]
                            let offloaded_paste = if let InputEvent::TextCommit {
                                ref text,
                                bracketed_paste_if_multiline,
                            } = event
                                && bracketed_paste_if_multiline
                                && (text.contains('\n') || text.contains('\r'))
                            {
                                let fg_proc = windows_impl::foreground_process_name();
                                match plan_text_commit(
                                    text,
                                    bracketed_paste_if_multiline,
                                    fg_proc.as_deref(),
                                ) {
                                    TextCommitPlan::TransientClipboardPaste {
                                        text: payload,
                                        shortcut,
                                    } => {
                                        clipboard_bg.send_transient_paste(
                                            payload,
                                            shortcut,
                                            desktop_epoch,
                                        );
                                        true
                                    }
                                    _ => false,
                                }
                            } else {
                                false
                            };
                            #[cfg(not(windows))]
                            let offloaded_paste = {
                                let _ = &clipboard_bg;
                                false
                            };
                            let logical_mode = logical_bg.load(Ordering::Acquire);
                            let target_px = if offloaded_paste {
                                None
                            } else {
                                dispatch_input_event_with_state_and_geometry(
                                    &event,
                                    monitor_bounds,
                                    &mut virtual_cursor,
                                    &mut relative_acc,
                                    geometry.as_deref(),
                                    logical_mode,
                                )
                            };
                            drop(_send_guard);
                            if let Some(ref cb) = post_send_cb {
                                cb();
                            }
                            if let Some(ref cb) = pointer_cb
                                && target_px.is_some()
                            {
                                cb(target_px, 0);
                            }
                        }
                        InputWorkerCmd::FastInput {
                            pkt,
                            monitor_bounds,
                            geometry,
                            desktop_epoch,
                            desktop_policy,
                        } => {
                            if !epoch_matches(desktop_epoch) {
                                continue;
                            }
                            #[cfg(windows)]
                            windows_impl::set_thread_desktop_context(
                                epoch_bg.load(Ordering::Acquire),
                                desktop_policy,
                            );
                            let _ = desktop_policy;
                            if matches!(
                                pkt.op_kind(),
                                Ok(FastInputOp::PointerMove | FastInputOp::Stylus)
                            ) {
                                relative_acc.reset();
                                last_delta_mode = PointerDeltaMode::DesktopAbsolute;
                                if let Some(ref rel_flag) = relative_mode_flag {
                                    rel_flag.store(false, Ordering::Relaxed);
                                }
                                #[cfg(windows)]
                                windows_impl::set_relative_mode_active_win32(false);
                            }
                            let target_px = {
                                let _send_guard = focus_arbitrator
                                    .as_deref()
                                    .map(FocusArbitrator::remote_send_guard);
                                let logical_mode = logical_bg.load(Ordering::Acquire);
                                dispatch_fast_input_with_state_and_geometry(
                                    &pkt,
                                    monitor_bounds,
                                    &mut virtual_cursor,
                                    &mut relative_acc,
                                    geometry.as_deref(),
                                    logical_mode,
                                )
                            };
                            if let Some(ref cb) = post_send_cb {
                                cb();
                            }
                            if let Some(ref cb) = pointer_cb
                                && matches!(
                                    pkt.op_kind(),
                                    Ok(FastInputOp::PointerMove
                                        | FastInputOp::PointerDelta
                                        | FastInputOp::Stylus)
                                )
                            {
                                cb(target_px, pkt.aux);
                            }
                        }
                        InputWorkerCmd::CoalescedDelta {
                            dx,
                            dy,
                            aux,
                            raw_relative,
                            is_fast,
                            monitor_bounds,
                            geometry,
                            desktop_epoch,
                            desktop_policy,
                        } => {
                            if !epoch_matches(desktop_epoch) {
                                continue;
                            }
                            #[cfg(windows)]
                            windows_impl::set_thread_desktop_context(
                                epoch_bg.load(Ordering::Acquire),
                                desktop_policy,
                            );
                            let _ = desktop_policy;
                            let os_cursor_hidden = os_cursor_hidden_flag
                                .as_ref()
                                .map(|f| f.load(Ordering::Relaxed))
                                .unwrap_or_else(crate::cursor::last_observed_os_cursor_hidden);
                            let (target_px, mode) = {
                                let _send_guard = focus_arbitrator
                                    .as_deref()
                                    .map(FocusArbitrator::remote_send_guard);
                                let logical_mode = logical_bg.load(Ordering::Acquire);
                                dispatch_pointer_delta_dual_mode_with_logical(
                                    dx,
                                    dy,
                                    raw_relative,
                                    os_cursor_hidden,
                                    monitor_bounds,
                                    &mut virtual_cursor,
                                    &mut relative_acc,
                                    geometry.as_deref(),
                                    logical_mode,
                                )
                            };
                            if let Some(ref cb) = post_send_cb {
                                cb();
                            }
                            let is_relative = mode == PointerDeltaMode::RelativeGame;
                            if let Some(ref rel_flag) = relative_mode_flag {
                                rel_flag.store(is_relative, Ordering::Relaxed);
                            }
                            let dpi_pct = geometry.as_deref().map(|g| g.dpi_percent).unwrap_or(100);
                            record_pointer_delta_telemetry(mode, dpi_pct);
                            let seq = if is_fast { aux } else { 0 };
                            if !is_relative {
                                if let Some(ref cb) = pointer_cb {
                                    cb(target_px, seq);
                                }
                            } else if last_delta_mode != PointerDeltaMode::RelativeGame
                                && let Some(ref cb) = pointer_cb
                            {
                                // Single hide wakeup on desktop -> relative transition; zero echo
                                // spam while remaining in Relative Game Mode.
                                cb(None, seq);
                            }
                            last_delta_mode = mode;
                        }
                        InputWorkerCmd::CoalescedScroll {
                            x_norm,
                            y_norm,
                            dx,
                            dy,
                            aux: _,
                            is_fast: _,
                            monitor_bounds,
                            geometry,
                            desktop_epoch,
                            desktop_policy,
                        } => {
                            if !epoch_matches(desktop_epoch) {
                                continue;
                            }
                            #[cfg(windows)]
                            windows_impl::set_thread_desktop_context(
                                epoch_bg.load(Ordering::Acquire),
                                desktop_policy,
                            );
                            let _ = desktop_policy;
                            let event = InputEvent::Scroll {
                                x_norm,
                                y_norm,
                                dx: dx as f32,
                                dy: dy as f32,
                                phase: ScrollPhase::Changed,
                            };
                            {
                                let _send_guard = focus_arbitrator
                                    .as_deref()
                                    .map(FocusArbitrator::remote_send_guard);
                                let logical_mode = logical_bg.load(Ordering::Acquire);
                                let _ = dispatch_input_event_with_state_and_geometry(
                                    &event,
                                    monitor_bounds,
                                    &mut virtual_cursor,
                                    &mut relative_acc,
                                    geometry.as_deref(),
                                    logical_mode,
                                );
                            }
                            if let Some(ref cb) = post_send_cb {
                                cb();
                            }
                        }
                        InputWorkerCmd::SetPointerMoveCallback(cb) => {
                            pointer_cb = cb;
                        }
                        InputWorkerCmd::SetOsCursorHiddenFlag(flag) => {
                            os_cursor_hidden_flag = flag;
                        }
                        InputWorkerCmd::SetRelativeModeFlag(flag) => {
                            relative_mode_flag = flag;
                        }
                        InputWorkerCmd::SetFocusArbitrator(arb) => {
                            focus_arbitrator = arb;
                        }
                        InputWorkerCmd::SetPostSendCallback(cb) => {
                            post_send_cb = cb;
                        }
                        InputWorkerCmd::ResetVirtualCursor => {
                            virtual_cursor.reset();
                            relative_acc.reset();
                            last_delta_mode = PointerDeltaMode::DesktopAbsolute;
                            if let Some(ref rel_flag) = relative_mode_flag {
                                rel_flag.store(false, Ordering::Relaxed);
                            }
                            reset_global_virtual_cursor();
                        }
                        InputWorkerCmd::SwitchSpace {
                            direction,
                            desktop_epoch,
                            desktop_policy,
                        } => {
                            if !epoch_matches(desktop_epoch) {
                                continue;
                            }
                            #[cfg(windows)]
                            windows_impl::set_thread_desktop_context(
                                epoch_bg.load(Ordering::Acquire),
                                desktop_policy,
                            );
                            let _ = desktop_policy;
                            {
                                let _send_guard = focus_arbitrator
                                    .as_deref()
                                    .map(FocusArbitrator::remote_send_guard);
                                dispatch_switch_space(direction);
                            }
                            if let Some(ref cb) = post_send_cb {
                                cb();
                            }
                        }
                        InputWorkerCmd::PinchZoom {
                            scale_delta,
                            desktop_epoch,
                            desktop_policy,
                        } => {
                            if !epoch_matches(desktop_epoch) {
                                continue;
                            }
                            #[cfg(windows)]
                            windows_impl::set_thread_desktop_context(
                                epoch_bg.load(Ordering::Acquire),
                                desktop_policy,
                            );
                            let _ = desktop_policy;
                            {
                                let _send_guard = focus_arbitrator
                                    .as_deref()
                                    .map(FocusArbitrator::remote_send_guard);
                                dispatch_pinch_zoom(scale_delta);
                            }
                            if let Some(ref cb) = post_send_cb {
                                cb();
                            }
                        }
                        InputWorkerCmd::ClipboardText(text) => {
                            clipboard_bg.send_text(text);
                        }
                        InputWorkerCmd::ClipboardImage { mime, bytes } => {
                            clipboard_bg.send_image(mime, bytes);
                        }
                        InputWorkerCmd::SetKeyTranslationMode(mode) => {
                            set_key_translation_mode(mode);
                        }
                        InputWorkerCmd::ReleaseAllKeys => {
                            release_all_held_keys();
                        }
                        InputWorkerCmd::Shutdown => break,
                    }
                }
                virtual_cursor.reset();
                relative_acc.reset();
                if let Some(ref rel_flag) = relative_mode_flag {
                    rel_flag.store(false, Ordering::Relaxed);
                }
                reset_global_virtual_cursor();
                release_all_held_keys();
            })
            .ok();

        Self {
            queue,
            clipboard_worker,
            active_desktop_epoch,
            logical_delta_mode,
            join_handle: Mutex::new(handle),
        }
    }

    fn enqueue(&self, cmd: InputWorkerCmd) {
        let (lock, cv) = &*self.queue;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let pushed = guard.push(cmd);
        let dropped = guard.stats.dropped_overflow;
        drop(guard);
        if pushed {
            cv.notify_one();
        } else if dropped == 1 || dropped.is_multiple_of(128) {
            tracing::warn!("Win32InputWorker queue overflow (total_dropped={dropped})");
        }
    }

    /// Returns a snapshot of bounded queue depth and coalescing/overflow counters.
    pub fn queue_stats(&self) -> InputWorkerQueueStats {
        let (lock, _) = &*self.queue;
        lock.lock().unwrap_or_else(|e| e.into_inner()).stats
    }

    /// Registers a callback fired immediately after synthetic pointer motion is resolved/sent.
    pub fn set_pointer_move_callback(&self, cb: Option<PointerMoveCallback>) {
        self.enqueue(InputWorkerCmd::SetPointerMoveCallback(cb));
    }

    /// Wires `CursorTrackerController::os_cursor_hidden_flag()` into the input worker so hidden OS
    /// cursors (`CURSOR_SHOWING == 0`) automatically switch `PointerDelta` into Relative Game Mode.
    pub fn set_os_cursor_hidden_flag(&self, flag: Option<Arc<AtomicBool>>) {
        self.enqueue(InputWorkerCmd::SetOsCursorHiddenFlag(flag));
    }

    /// Wires `CursorTrackerController::relative_mode_flag()` into the input worker so cursor
    /// tracking suppresses synthetic `visible = true` echoes while Relative Game Mode is active.
    pub fn set_relative_mode_flag(&self, flag: Option<Arc<AtomicBool>>) {
        self.enqueue(InputWorkerCmd::SetRelativeModeFlag(flag));
    }

    /// Wires a shared [`FocusArbitrator`] into the input worker so `record_remote_send_complete_now()`
    /// stamps `last_remote_tick_ms` immediately before and after every `SendInput` dispatch on the
    /// worker thread without re-sampling `GetLastInputInfo()` against queued/concurrent synthetic
    /// events (ingress already latches true local physical HID before enqueueing).
    pub fn set_focus_arbitrator(&self, arbitrator: Option<Arc<FocusArbitrator>>) {
        self.clipboard_worker
            .set_focus_arbitrator(arbitrator.clone());
        self.enqueue(InputWorkerCmd::SetFocusArbitrator(arbitrator));
    }

    /// Registers an optional hook invoked on the worker thread immediately after each input
    /// command finishes executing (useful for custom post-send telemetry or deterministic tests).
    pub fn set_post_send_callback(&self, cb: Option<PostSendInputCallback>) {
        self.enqueue(InputWorkerCmd::SetPostSendCallback(cb));
    }

    /// Clears the cached floating-point virtual cursor position (e.g. on display switch or session stop).
    pub fn reset_virtual_cursor(&self) {
        self.enqueue(InputWorkerCmd::ResetVirtualCursor);
    }

    pub fn set_active_desktop_epoch(&self, epoch: u64) {
        self.active_desktop_epoch.store(epoch, Ordering::Release);
    }

    /// Toggles v0.8.3+ logical-point `PointerDelta` DPI scaling (`true` ONLY when peer negotiated
    /// `ProtocolExtensionCapabilities { supports_display_geometry_v2: true }`, `false` for legacy
    /// v0.8.1/v0.8.2 encoded-pixel space scaling).
    pub fn set_logical_delta_mode(&self, enabled: bool) {
        self.logical_delta_mode.store(enabled, Ordering::Release);
    }

    pub fn logical_delta_mode(&self) -> bool {
        self.logical_delta_mode.load(Ordering::Acquire)
    }

    pub fn send_input(&self, event: InputEvent, monitor_bounds: (i32, i32, i32, i32)) {
        self.send_input_with_geometry(event, monitor_bounds, None, None);
    }

    pub fn send_input_with_geometry(
        &self,
        event: InputEvent,
        monitor_bounds: (i32, i32, i32, i32),
        geometry: Option<Arc<crate::display::DisplayGeometrySnapshot>>,
        desktop_epoch: Option<u64>,
    ) {
        self.send_input_with_geometry_and_policy(
            event,
            monitor_bounds,
            geometry,
            desktop_epoch,
            crate::lock_screen::DesktopSwitchPolicy::AnyActiveInput,
        );
    }

    pub fn send_input_with_geometry_and_policy(
        &self,
        event: InputEvent,
        monitor_bounds: (i32, i32, i32, i32),
        geometry: Option<Arc<crate::display::DisplayGeometrySnapshot>>,
        desktop_epoch: Option<u64>,
        desktop_policy: crate::lock_screen::DesktopSwitchPolicy,
    ) {
        self.enqueue(InputWorkerCmd::Input {
            event,
            monitor_bounds,
            geometry,
            desktop_epoch,
            desktop_policy,
        });
    }

    pub fn send_fast_input(&self, pkt: FastInputPacket, monitor_bounds: (i32, i32, i32, i32)) {
        self.send_fast_input_with_geometry(pkt, monitor_bounds, None, None);
    }

    pub fn send_fast_input_with_geometry(
        &self,
        pkt: FastInputPacket,
        monitor_bounds: (i32, i32, i32, i32),
        geometry: Option<Arc<crate::display::DisplayGeometrySnapshot>>,
        desktop_epoch: Option<u64>,
    ) {
        self.send_fast_input_with_geometry_and_policy(
            pkt,
            monitor_bounds,
            geometry,
            desktop_epoch,
            crate::lock_screen::DesktopSwitchPolicy::AnyActiveInput,
        );
    }

    pub fn send_fast_input_with_geometry_and_policy(
        &self,
        pkt: FastInputPacket,
        monitor_bounds: (i32, i32, i32, i32),
        geometry: Option<Arc<crate::display::DisplayGeometrySnapshot>>,
        desktop_epoch: Option<u64>,
        desktop_policy: crate::lock_screen::DesktopSwitchPolicy,
    ) {
        self.enqueue(InputWorkerCmd::FastInput {
            pkt,
            monitor_bounds,
            geometry,
            desktop_epoch,
            desktop_policy,
        });
    }

    pub fn send_switch_space(&self, direction: i8) {
        self.send_switch_space_epoch(direction, None);
    }

    pub fn send_switch_space_epoch(&self, direction: i8, desktop_epoch: Option<u64>) {
        self.send_switch_space_with_policy(
            direction,
            desktop_epoch,
            crate::lock_screen::DesktopSwitchPolicy::AnyActiveInput,
        );
    }

    pub fn send_switch_space_with_policy(
        &self,
        direction: i8,
        desktop_epoch: Option<u64>,
        desktop_policy: crate::lock_screen::DesktopSwitchPolicy,
    ) {
        self.enqueue(InputWorkerCmd::SwitchSpace {
            direction,
            desktop_epoch,
            desktop_policy,
        });
    }

    pub fn send_pinch_zoom(&self, scale_delta: f32) {
        self.send_pinch_zoom_epoch(scale_delta, None);
    }

    pub fn send_pinch_zoom_epoch(&self, scale_delta: f32, desktop_epoch: Option<u64>) {
        self.send_pinch_zoom_with_policy(
            scale_delta,
            desktop_epoch,
            crate::lock_screen::DesktopSwitchPolicy::AnyActiveInput,
        );
    }

    pub fn send_pinch_zoom_with_policy(
        &self,
        scale_delta: f32,
        desktop_epoch: Option<u64>,
        desktop_policy: crate::lock_screen::DesktopSwitchPolicy,
    ) {
        self.enqueue(InputWorkerCmd::PinchZoom {
            scale_delta,
            desktop_epoch,
            desktop_policy,
        });
    }

    pub fn send_clipboard_text(&self, text: String) {
        self.clipboard_worker.send_text(text);
    }

    pub fn send_clipboard_image(&self, mime: String, bytes: Vec<u8>) {
        self.clipboard_worker.send_image(mime, bytes);
    }

    pub fn set_key_translation_mode(&self, mode: KeyTranslationMode) {
        self.enqueue(InputWorkerCmd::SetKeyTranslationMode(mode));
    }

    pub fn release_all_keys(&self) {
        self.enqueue(InputWorkerCmd::ReleaseAllKeys);
    }
}

impl Drop for Win32InputWorker {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.queue;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.closed = true;
            guard.items.push_back(InputWorkerCmd::Shutdown);
            guard.stats.depth = guard.items.len();
            cv.notify_all();
        }
        if let Ok(mut guard) = self.join_handle.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
        self.clipboard_worker.shutdown();
    }
}

pub const STYLUS_FLAG_CONTACT: u8 = 0x01;
pub const STYLUS_FLAG_HOVER: u8 = 0x02;
pub const STYLUS_FLAG_BARREL: u8 = 0x04;
pub const STYLUS_FLAG_ERASER: u8 = 0x08;

/// Normalized Win32 pen parameters derived from a binary `FastInputPacket` (`op == 4`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Win32PenParams {
    pub screen_x: i32,
    pub screen_y: i32,
    pub pressure: u32,
    pub tilt_x: i32,
    pub tilt_y: i32,
    pub in_contact: bool,
    pub in_hover: bool,
    pub barrel: bool,
    pub eraser: bool,
}

/// Converts normalized stylus fields (`x_norm`, `y_norm`, `pressure`, `tilt_x`, `tilt_y`, `flags`)
/// into Win32 `POINTER_PEN_INFO` coordinates, pressure (`0..=1024`), and tilt (`-90..=90` deg)
/// using the unified physical-pixel transform shared with `display_geometry.rs`.
pub fn map_stylus_to_pen_params(
    pkt: &FastInputPacket,
    monitor_rect: (i32, i32, i32, i32),
) -> Win32PenParams {
    let (screen_x, screen_y) = crate::display::norm_to_screen_px_rect(
        pkt.f0,
        pkt.f1,
        crate::display::DisplayRectPx::from_tuple(monitor_rect),
    );
    map_stylus_to_pen_params_at_screen_px(pkt, screen_x, screen_y)
}

/// Converts stylus packet metadata using an immutable [`crate::display::DisplayGeometrySnapshot`].
pub fn map_stylus_to_pen_params_with_geometry(
    pkt: &FastInputPacket,
    geometry: &crate::display::DisplayGeometrySnapshot,
) -> Win32PenParams {
    let (screen_x, screen_y) = geometry.norm_to_screen_px(pkt.f0, pkt.f1);
    map_stylus_to_pen_params_at_screen_px(pkt, screen_x, screen_y)
}

fn map_stylus_to_pen_params_at_screen_px(
    pkt: &FastInputPacket,
    screen_x: i32,
    screen_y: i32,
) -> Win32PenParams {
    let in_contact = (pkt.flags & STYLUS_FLAG_CONTACT) != 0;
    let in_hover = (pkt.flags & STYLUS_FLAG_HOVER) != 0;
    let barrel = (pkt.flags & STYLUS_FLAG_BARREL) != 0;
    let eraser = (pkt.flags & STYLUS_FLAG_ERASER) != 0;
    let pressure = if in_contact {
        (pkt.f2.clamp(0.0, 1.0) * 1024.0).round() as u32
    } else {
        0
    };
    let tilt_x = (pkt.f3.clamp(-1.0, 1.0) * 90.0).round() as i32;
    let tilt_y = (pkt.f4.clamp(-1.0, 1.0) * 90.0).round() as i32;
    Win32PenParams {
        screen_x,
        screen_y,
        pressure,
        tilt_x,
        tilt_y,
        in_contact,
        in_hover,
        barrel,
        eraser,
    }
}

/// Returns `true` when screen pixel point `pt` lies strictly inside `monitor_bounds`
/// `(left, top, width, height)`.
pub fn is_point_in_monitor(pt: (i32, i32), monitor_bounds: (i32, i32, i32, i32)) -> bool {
    let (ml, mt, mw, mh) = monitor_bounds;
    mw > 0
        && mh > 0
        && pt.0 >= ml
        && pt.0 < ml.saturating_add(mw)
        && pt.1 >= mt
        && pt.1 < mt.saturating_add(mh)
}

/// Grace window during which `VirtualCursorState` trusts its cached floating-point cursor
/// coordinate over lagging asynchronous `GetCursorPos()` readbacks (matching macOS `InputAndAXEngine`).
pub const SYNTHETIC_CURSOR_GRACE: Duration = Duration::from_millis(60);

/// Converts normalized `[0.0, 1.0]` coordinates inside `monitor_bounds` `(left, top, width, height)`
/// into floating-point desktop pixel coordinates matching `map_norm_to_virtual_desktop`.
#[inline]
pub fn norm_to_abs_f64(
    x_norm: f32,
    y_norm: f32,
    monitor_bounds: (i32, i32, i32, i32),
) -> (f64, f64) {
    let (ml, mt, mw, mh) = monitor_bounds;
    let abs_x = f64::from(ml) + f64::from(x_norm.clamp(0.0, 1.0)) * f64::from(mw.max(1) - 1);
    let abs_y = f64::from(mt) + f64::from(y_norm.clamp(0.0, 1.0)) * f64::from(mh.max(1) - 1);
    (abs_x, abs_y)
}

/// Floating-point virtual cursor cache mirroring macOS `InputAndAXEngine.virtualCursorPos`.
///
/// Accumulates sub-pixel relative trackpad deltas in `f64` so slow deceleration tails never stall
/// at `dx.round() == 0`, and prevents asynchronous Win32 `SendInput` latency from letting stale
/// `GetCursorPos()` samples swallow rapid consecutive deltas.
/// Automatically re-syncs to `live_pos` once `SYNTHETIC_CURSOR_GRACE` expires (preserving real
/// physical mouse movement), on `sync_absolute`, on monitor bounds change, or on `reset`.
#[derive(Clone, Copy, Debug, Default)]
pub struct VirtualCursorState {
    pos: Option<(f64, f64)>,
    last_sent_px: Option<(i32, i32)>,
    last_bounds: Option<(i32, i32, i32, i32)>,
    last_synthetic_write: Option<Instant>,
}

impl VirtualCursorState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Invalidates cached cursor state (e.g. session disconnect or display switch).
    pub fn reset(&mut self) {
        self.pos = None;
        self.last_sent_px = None;
        self.last_bounds = None;
        self.last_synthetic_write = None;
    }

    /// Current cached sub-pixel position, if populated.
    pub fn cached_pos(&self) -> Option<(f64, f64)> {
        self.pos
    }

    fn clamp_to_bounds(x: f64, y: f64, monitor_bounds: (i32, i32, i32, i32)) -> (f64, f64) {
        let (ml, mt, mw, mh) = monitor_bounds;
        let w = mw.max(1);
        let h = mh.max(1);
        let max_x = ml.saturating_add(w - 1) as f64;
        let max_y = mt.saturating_add(h - 1) as f64;
        let cx = if x.is_finite() {
            x.clamp(ml as f64, max_x)
        } else {
            ml.saturating_add(w / 2) as f64
        };
        let cy = if y.is_finite() {
            y.clamp(mt as f64, max_y)
        } else {
            mt.saturating_add(h / 2) as f64
        };
        (cx, cy)
    }

    fn is_synthetic_fresh(&self, monitor_bounds: (i32, i32, i32, i32), now: Instant) -> bool {
        if self.last_bounds != Some(monitor_bounds) {
            return false;
        }
        let Some(pos) = self.pos else {
            return false;
        };
        let px = (pos.0.round() as i32, pos.1.round() as i32);
        if !is_point_in_monitor(px, monitor_bounds) {
            return false;
        }
        self.last_synthetic_write
            .is_some_and(|t| now >= t && now.duration_since(t) < SYNTHETIC_CURSOR_GRACE)
    }

    /// Returns `true` when the cache holds a fresh in-bounds synthetic coordinate for `monitor_bounds`.
    pub fn has_fresh_in_bounds(&self, monitor_bounds: (i32, i32, i32, i32), now: Instant) -> bool {
        self.is_synthetic_fresh(monitor_bounds, now)
    }

    /// Returns the cached rounded screen pixel if `last_bounds == Some(monitor_bounds)` and in-bounds.
    pub fn cached_pixel_in_bounds(
        &self,
        monitor_bounds: (i32, i32, i32, i32),
    ) -> Option<(i32, i32)> {
        if self.last_bounds != Some(monitor_bounds) {
            return None;
        }
        let pos = self.pos?;
        let px = (pos.0.round() as i32, pos.1.round() as i32);
        is_point_in_monitor(px, monitor_bounds).then_some(px)
    }

    /// Synchronizes the cached cursor position after an absolute pointer move, click, tap, or stylus event.
    pub fn sync_absolute(
        &mut self,
        abs_x: f64,
        abs_y: f64,
        monitor_bounds: (i32, i32, i32, i32),
        now: Instant,
    ) -> (i32, i32) {
        let (cx, cy) = Self::clamp_to_bounds(abs_x, abs_y, monitor_bounds);
        let px = (cx.round() as i32, cy.round() as i32);
        self.pos = Some((cx, cy));
        self.last_sent_px = Some(px);
        self.last_bounds = Some(monitor_bounds);
        self.last_synthetic_write = Some(now);
        px
    }

    /// Resolves the effective floating-point starting point for a relative delta update.
    pub fn resolve_effective_point(
        &self,
        live_pos: Option<(i32, i32)>,
        monitor_bounds: (i32, i32, i32, i32),
        now: Instant,
    ) -> (f64, f64) {
        let (ml, mt, mw, mh) = monitor_bounds;
        let w = mw.max(1);
        let h = mh.max(1);
        let bounds_match = self.last_bounds == Some(monitor_bounds);
        let cached_in_bounds = bounds_match
            && self.pos.is_some_and(|p| {
                is_point_in_monitor((p.0.round() as i32, p.1.round() as i32), monitor_bounds)
            });
        if let Some(live) = live_pos
            && is_point_in_monitor(live, monitor_bounds)
        {
            let synthetic_fresh = cached_in_bounds
                && self
                    .last_synthetic_write
                    .is_some_and(|t| now >= t && now.duration_since(t) < SYNTHETIC_CURSOR_GRACE);
            if !synthetic_fresh {
                return (f64::from(live.0), f64::from(live.1));
            }
        }
        if cached_in_bounds && let Some(pos) = self.pos {
            return pos;
        }
        (
            f64::from(ml.saturating_add(w / 2)),
            f64::from(mt.saturating_add(h / 2)),
        )
    }

    /// Accumulates a relative trackpad delta `(dx, dy)` in `f64` inside `monitor_bounds`.
    /// Returns `(target_screen_px, should_send_input)`.
    pub fn apply_delta(
        &mut self,
        live_pos: Option<(i32, i32)>,
        dx: f32,
        dy: f32,
        monitor_bounds: (i32, i32, i32, i32),
        now: Instant,
    ) -> ((i32, i32), bool) {
        self.apply_delta_f64(live_pos, f64::from(dx), f64::from(dy), monitor_bounds, now)
    }

    /// High-precision `f64` relative trackpad delta accumulator inside `monitor_bounds`.
    /// Returns `(target_screen_px, should_send_input)`.
    pub fn apply_delta_f64(
        &mut self,
        live_pos: Option<(i32, i32)>,
        dx: f64,
        dy: f64,
        monitor_bounds: (i32, i32, i32, i32),
        now: Instant,
    ) -> ((i32, i32), bool) {
        let synthetic_fresh = self.is_synthetic_fresh(monitor_bounds, now);
        let live_inside = live_pos.is_some_and(|p| is_point_in_monitor(p, monitor_bounds));
        let prev_sent_px = if synthetic_fresh {
            self.last_sent_px
        } else {
            None
        };
        let (base_x, base_y) = self.resolve_effective_point(live_pos, monitor_bounds, now);

        let step_x = if dx.is_finite() {
            dx.clamp(-100_000.0, 100_000.0)
        } else {
            0.0
        };
        let step_y = if dy.is_finite() {
            dy.clamp(-100_000.0, 100_000.0)
        } else {
            0.0
        };

        let (nx_f, ny_f) = Self::clamp_to_bounds(base_x + step_x, base_y + step_y, monitor_bounds);
        let target_px = (nx_f.round() as i32, ny_f.round() as i32);

        let should_send = if synthetic_fresh {
            prev_sent_px != Some(target_px)
        } else {
            !live_inside || live_pos != Some(target_px)
        };

        if step_x != 0.0
            || step_y != 0.0
            || !live_inside
            || self.last_bounds != Some(monitor_bounds)
        {
            self.pos = Some((nx_f, ny_f));
            self.last_bounds = Some(monitor_bounds);
            self.last_synthetic_write = Some(now);
            if should_send {
                self.last_sent_px = Some(target_px);
            } else if prev_sent_px.is_none() && live_inside {
                self.last_sent_px = live_pos;
            }
        }

        (target_px, should_send)
    }
}

/// Plans an optional pre-button-press cursor anchor move for `PointerButton { use_current_pos: true }`:
/// - When `virtual_cursor` holds a fresh in-bounds coordinate that differs from `live_pos` (`GetCursorPos()`)
///   by `> 1px` (or `live_pos` is out-of-bounds / `None`), returns `Some(vc_px)` so `dispatch_win32`
///   prepends `MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` before the button press
///   (matching macOS `InputAndAXEngine.swift:1166-1174`).
/// - When `live_pos` wandered outside `effective_bounds` (e.g. physical cursor on Primary while
///   remote session views VDD), resumes from `virtual_cursor`'s cached in-bounds coordinate on
///   `effective_bounds` rather than warping to `(0.5, 0.5)` center.
pub fn plan_use_current_pos_button_anchor(
    virtual_cursor: &mut VirtualCursorState,
    live_pos: Option<(i32, i32)>,
    effective_bounds: (i32, i32, i32, i32),
    now: Instant,
) -> Option<(i32, i32)> {
    let live_in_bounds = live_pos.filter(|&p| is_point_in_monitor(p, effective_bounds));
    if virtual_cursor.has_fresh_in_bounds(effective_bounds, now)
        && let Some(vc_px) = virtual_cursor.cached_pixel_in_bounds(effective_bounds)
    {
        let within_1px = live_in_bounds
            .is_some_and(|(lx, ly)| (vc_px.0 - lx).abs() <= 1 && (vc_px.1 - ly).abs() <= 1);
        return if within_1px { None } else { Some(vc_px) };
    }
    if live_in_bounds.is_some() {
        return None;
    }
    if let Some(cached_px) = virtual_cursor.cached_pixel_in_bounds(effective_bounds) {
        return Some(virtual_cursor.sync_absolute(
            f64::from(cached_px.0),
            f64::from(cached_px.1),
            effective_bounds,
            now,
        ));
    }
    let (cx, cy) = apply_clamped_delta_in_monitor(None, 0.0, 0.0, effective_bounds);
    Some(virtual_cursor.sync_absolute(f64::from(cx), f64::from(cy), effective_bounds, now))
}

/// Applies a relative trackpad delta `(dx, dy)` while clamping strictly inside `monitor_bounds`
/// `(left, top, width, height)`.
///
/// If `cur_pos` is `Some((cx, cy))` and inside `monitor_bounds`, adds `(dx.round(), dy.round())`
/// to `(cx, cy)`. Otherwise (cursor is unknown or stranded on another monitor such as primary
/// `DISPLAY1` after login/unlock), teleports to the center of `monitor_bounds` first, applies
/// the delta, and clamps strictly inside `[left, left+width-1] x [top, top+height-1]`.
pub fn apply_clamped_delta_in_monitor(
    cur_pos: Option<(i32, i32)>,
    dx: f32,
    dy: f32,
    monitor_bounds: (i32, i32, i32, i32),
) -> (i32, i32) {
    let (ml, mt, mw, mh) = monitor_bounds;
    let w = mw.max(1);
    let h = mh.max(1);
    let max_x = ml.saturating_add(w - 1);
    let max_y = mt.saturating_add(h - 1);

    let (base_x, base_y) = match cur_pos {
        Some(pos) if is_point_in_monitor(pos, (ml, mt, w, h)) => pos,
        _ => (ml.saturating_add(w / 2), mt.saturating_add(h / 2)),
    };

    let step_x = if dx.is_finite() {
        dx.round().clamp(-100_000.0, 100_000.0) as i32
    } else {
        0
    };
    let step_y = if dy.is_finite() {
        dy.round().clamp(-100_000.0, 100_000.0) as i32
    } else {
        0
    };

    (
        base_x.saturating_add(step_x).clamp(ml, max_x),
        base_y.saturating_add(step_y).clamp(mt, max_y),
    )
}

/// Maps an absolute desktop pixel coordinate `(abs_x, abs_y)` into the Windows virtual desktop
/// `[0..=65535]` coordinate space for `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`, targeting
/// the pixel center so every single-pixel step survives Win32 coordinate scaling cleanly.
pub fn map_screen_px_to_virtual_desktop(
    abs_x: i32,
    abs_y: i32,
    virtual_desktop: (i32, i32, i32, i32),
) -> (i32, i32) {
    crate::display::screen_px_to_virtual_desktop_rect(
        abs_x,
        abs_y,
        crate::display::DisplayRectPx::from_tuple(virtual_desktop),
    )
}

/// Maps normalized display coordinates `[0.0, 1.0]` inside `monitor_rect` `(left, top, w, h)`
/// onto the Windows virtual desktop `[0..=65535]` coordinate space for `MOUSEEVENTF_VIRTUALDESK`,
/// using the unified physical pixel-center transform shared with `display_geometry.rs`.
pub fn map_norm_to_virtual_desktop(
    x_norm: f32,
    y_norm: f32,
    monitor_rect: (i32, i32, i32, i32),
    virtual_desktop: (i32, i32, i32, i32),
) -> (i32, i32) {
    let (abs_x, abs_y) = crate::display::norm_to_screen_px_rect(
        x_norm,
        y_norm,
        crate::display::DisplayRectPx::from_tuple(monitor_rect),
    );
    map_screen_px_to_virtual_desktop(abs_x, abs_y, virtual_desktop)
}

/// Returns `true` when `ch` should be typed on Windows LogonUI using hardware `VkKeyScanW` +
/// `MapVirtualKeyW(MAPVK_VK_TO_VSC)` scancodes instead of `KEYEVENTF_UNICODE` fallback.
///
/// Printable ASCII characters (`' '..='~'`) use hardware VK + scancode injection so Windows 11
/// LogonUI / Windows Hello PIN boxes never drop characters; non-ASCII characters fall back to
/// `KEYEVENTF_UNICODE`.
pub fn classify_unlock_char_vk(ch: char) -> bool {
    ch.is_ascii() && !ch.is_ascii_control()
}

/// Decoded virtual-key + modifier state returned by Win32 `VkKeyScanExW`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VkScanStroke {
    pub vk: u16,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

/// Decodes a Win32 `VkKeyScanExW` return value into a [`VkScanStroke`].
/// Returns `None` if unmapped (`-1` or `0xFF` low byte) or if unsupported layout modifier bits
/// (beyond Shift/Ctrl/Alt) are set so callers fall back safely to `KEYEVENTF_UNICODE`.
pub fn decode_vk_key_scan_result(scan_res: i16) -> Option<VkScanStroke> {
    if scan_res == -1 {
        return None;
    }
    let raw = scan_res as u16;
    let vk = raw & 0x00FF;
    let shift_state = (raw >> 8) as u8;
    if vk == 0x00FF || (shift_state & !0x07) != 0 {
        return None;
    }
    Some(VkScanStroke {
        vk,
        shift: (shift_state & 0x01) != 0,
        ctrl: (shift_state & 0x02) != 0,
        alt: (shift_state & 0x04) != 0,
    })
}

/// Planned Win32 keystroke representation for one unlock character under the active foreground HKL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnlockCharPlan {
    HardwareVk(VkScanStroke),
    UnicodeUtf16(Vec<u16>),
}

/// Plans keystroke injection for `ch` using `vk_scan_ex` (backed by `VkKeyScanExW(ch, hkl)` on
/// Windows), falling back cleanly to `KEYEVENTF_UNICODE` UTF-16 code units whenever `ch` is
/// non-ASCII or unmappable under the active foreground keyboard layout.
pub fn plan_unlock_char_injection<F>(ch: char, mut vk_scan_ex: F) -> UnlockCharPlan
where
    F: FnMut(u16) -> i16,
{
    if classify_unlock_char_vk(ch)
        && let Some(stroke) = decode_vk_key_scan_result(vk_scan_ex(ch as u16))
    {
        return UnlockCharPlan::HardwareVk(stroke);
    }
    let mut utf16 = [0u16; 2];
    let units = ch.encode_utf16(&mut utf16);
    UnlockCharPlan::UnicodeUtf16(units.to_vec())
}

/// Discrete keystroke operation emitted by [`run_winlogon_unlock_sequence`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnlockInjectionOp {
    TriggerSas,
    TapSpace,
    CtrlDown,
    TapA,
    CtrlUp,
    TapBackspace,
    TypeChar { ch: char, plan: UnlockCharPlan },
    TapReturn,
}

/// Minimum settle wait after `SendSAS` + `Space` before polling credential UI readiness.
pub const WINLOGON_WAKE_MIN_SETTLE: std::time::Duration = std::time::Duration::from_millis(80);
/// Upper bound for waiting on the Winlogon lock curtain animation (down from 700ms blind sleep).
pub const WINLOGON_WAKE_MAX_SLEEP: std::time::Duration = std::time::Duration::from_millis(350);
/// Polling slice used during interruptible Winlogon unlock sleeps & readiness checks.
pub const WINLOGON_WAKE_POLL_SLICE: std::time::Duration = std::time::Duration::from_millis(15);
/// Inter-step delay between `CtrlDown`, `A`, `CtrlUp`, and `Backspace` (safe Win32 queue floor).
pub const WINLOGON_CLEAR_STEP_SLEEP: std::time::Duration = std::time::Duration::from_millis(10);
/// Post-clear settle before typing credential characters.
pub const WINLOGON_POST_CLEAR_SLEEP: std::time::Duration = std::time::Duration::from_millis(30);
/// Inter-character delay while typing credentials on Winlogon (down from 22ms).
pub const WINLOGON_CHAR_SLEEP: std::time::Duration = std::time::Duration::from_millis(8);
/// Pre-Return settle after typing the last credential character (down from 100ms).
pub const WINLOGON_PRE_ENTER_SLEEP: std::time::Duration = std::time::Duration::from_millis(40);

fn unlock_sleep_interruptible<V>(
    total: std::time::Duration,
    cancel: &std::sync::atomic::AtomicBool,
    verify_winlogon_desktop: &mut V,
) -> bool
where
    V: FnMut() -> bool,
{
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    let start = Instant::now();
    while start.elapsed() < total {
        if cancel.load(Ordering::Acquire) || !verify_winlogon_desktop() {
            return false;
        }
        let remain = total
            .saturating_sub(start.elapsed())
            .min(WINLOGON_WAKE_POLL_SLICE);
        if !remain.is_zero() {
            std::thread::sleep(remain);
        }
    }
    !cancel.load(Ordering::Acquire) && verify_winlogon_desktop()
}

/// Interruptible bounded wait after `TriggerSas` + `TapSpace`: enforces a short `min_settle`
/// floor, then exits early as soon as `is_credential_ui_ready()` returns `true` (or at
/// `max_wait`), verifying `!cancel && verify_winlogon_desktop()` on every slice.
fn unlock_wake_wait_until_ready<V, R>(
    min_settle: std::time::Duration,
    max_wait: std::time::Duration,
    cancel: &std::sync::atomic::AtomicBool,
    verify_winlogon_desktop: &mut V,
    is_credential_ui_ready: &mut R,
) -> bool
where
    V: FnMut() -> bool,
    R: FnMut() -> bool,
{
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    let effective_min = min_settle.min(max_wait);
    if !unlock_sleep_interruptible(effective_min, cancel, verify_winlogon_desktop) {
        return false;
    }
    if max_wait <= effective_min {
        return true;
    }
    let start = Instant::now();
    let extra_budget = max_wait.saturating_sub(effective_min);
    while start.elapsed() < extra_budget {
        if cancel.load(Ordering::Acquire) || !verify_winlogon_desktop() {
            return false;
        }
        if is_credential_ui_ready() {
            return !cancel.load(Ordering::Acquire) && verify_winlogon_desktop();
        }
        let remain = extra_budget
            .saturating_sub(start.elapsed())
            .min(WINLOGON_WAKE_POLL_SLICE);
        if !remain.is_zero() {
            std::thread::sleep(remain);
        }
    }
    !cancel.load(Ordering::Acquire) && verify_winlogon_desktop()
}

/// Pure-Rust cancellable and desktop-verified Winlogon unlock driver with live credential-UI
/// readiness detection.
///
/// Verifies `!cancel.load(Ordering::Acquire) && verify_winlogon_desktop()` immediately before
/// EVERY operation (`SendSAS`, `Space`, `Ctrl+A`, `Backspace`, every password character, and
/// `Return`) and during every sleep slice, aborting immediately with zero leakage onto `Default`.
///
/// When `wake_curtain_first` is `true`:
/// - If `is_credential_ui_ready()` is ALREADY `true` on entry, skips redundant `TriggerSas` +
///   `TapSpace` + curtain animation wait completely.
/// - Otherwise emits `TriggerSas` + `TapSpace` and waits up to `wake_sleep`, exiting early once
///   `is_credential_ui_ready()` becomes `true` after `min_wake_settle`.
#[allow(clippy::too_many_arguments)]
pub fn run_winlogon_unlock_sequence_with_readiness<V, R, K, E>(
    text: &str,
    wake_curtain_first: bool,
    press_enter: bool,
    cancel: &std::sync::atomic::AtomicBool,
    min_wake_settle: std::time::Duration,
    wake_sleep: std::time::Duration,
    clear_step_sleep: std::time::Duration,
    post_clear_sleep: std::time::Duration,
    char_sleep: std::time::Duration,
    pre_enter_sleep: std::time::Duration,
    mut verify_winlogon_desktop: V,
    mut is_credential_ui_ready: R,
    mut vk_scan_ex: K,
    mut emit: E,
) -> bool
where
    V: FnMut() -> bool,
    R: FnMut() -> bool,
    K: FnMut(u16) -> i16,
    E: FnMut(UnlockInjectionOp),
{
    use std::sync::atomic::Ordering;

    let check = |v: &mut V| -> bool { !cancel.load(Ordering::Acquire) && v() };

    if !check(&mut verify_winlogon_desktop) {
        return false;
    }

    if wake_curtain_first && !is_credential_ui_ready() {
        emit(UnlockInjectionOp::TriggerSas);
        if !check(&mut verify_winlogon_desktop) {
            return false;
        }
        emit(UnlockInjectionOp::TapSpace);
        if !unlock_wake_wait_until_ready(
            min_wake_settle,
            wake_sleep,
            cancel,
            &mut verify_winlogon_desktop,
            &mut is_credential_ui_ready,
        ) {
            return false;
        }
    }

    // Clear stale credential text with hardware Ctrl+A + Backspace ONLY if still on Winlogon.
    if !check(&mut verify_winlogon_desktop) {
        return false;
    }
    emit(UnlockInjectionOp::CtrlDown);
    let ctrl_step_ok =
        unlock_sleep_interruptible(clear_step_sleep, cancel, &mut verify_winlogon_desktop);
    if !ctrl_step_ok {
        // Release Control if Winlogon is still active; NEVER send `A` or Backspace once cancelled.
        if verify_winlogon_desktop() {
            emit(UnlockInjectionOp::CtrlUp);
        }
        return false;
    }
    emit(UnlockInjectionOp::TapA);
    let after_a_ok =
        unlock_sleep_interruptible(clear_step_sleep, cancel, &mut verify_winlogon_desktop);
    if verify_winlogon_desktop() {
        emit(UnlockInjectionOp::CtrlUp);
    }
    if !after_a_ok {
        return false;
    }
    if !unlock_sleep_interruptible(clear_step_sleep, cancel, &mut verify_winlogon_desktop) {
        return false;
    }
    emit(UnlockInjectionOp::TapBackspace);
    if !unlock_sleep_interruptible(post_clear_sleep, cancel, &mut verify_winlogon_desktop) {
        return false;
    }

    for ch in text.chars() {
        if ch == '\r' || ch == '\n' {
            continue;
        }
        if !check(&mut verify_winlogon_desktop) {
            return false;
        }
        let plan = plan_unlock_char_injection(ch, &mut vk_scan_ex);
        if !check(&mut verify_winlogon_desktop) {
            return false;
        }
        emit(UnlockInjectionOp::TypeChar { ch, plan });
        if !unlock_sleep_interruptible(char_sleep, cancel, &mut verify_winlogon_desktop) {
            return false;
        }
    }

    if press_enter {
        if !unlock_sleep_interruptible(pre_enter_sleep, cancel, &mut verify_winlogon_desktop) {
            return false;
        }
        if !check(&mut verify_winlogon_desktop) {
            return false;
        }
        emit(UnlockInjectionOp::TapReturn);
    }

    true
}

/// Pure-Rust cancellable and desktop-verified Winlogon unlock driver (fixed wake-wait variant
/// delegating to [`run_winlogon_unlock_sequence_with_readiness`]).
#[allow(clippy::too_many_arguments)]
pub fn run_winlogon_unlock_sequence<V, K, E>(
    text: &str,
    wake_curtain_first: bool,
    press_enter: bool,
    cancel: &std::sync::atomic::AtomicBool,
    wake_sleep: std::time::Duration,
    clear_step_sleep: std::time::Duration,
    post_clear_sleep: std::time::Duration,
    char_sleep: std::time::Duration,
    pre_enter_sleep: std::time::Duration,
    verify_winlogon_desktop: V,
    vk_scan_ex: K,
    emit: E,
) -> bool
where
    V: FnMut() -> bool,
    K: FnMut(u16) -> i16,
    E: FnMut(UnlockInjectionOp),
{
    run_winlogon_unlock_sequence_with_readiness(
        text,
        wake_curtain_first,
        press_enter,
        cancel,
        wake_sleep,
        wake_sleep,
        clear_step_sleep,
        post_clear_sleep,
        char_sleep,
        pre_enter_sleep,
        verify_winlogon_desktop,
        || false,
        vk_scan_ex,
        emit,
    )
}

/// Cancellable Winlogon unlock typing bound to session liveness & lock state via `cancel`.
///
/// Verifies the active input desktop is strictly `"Winlogon"` immediately before EVERY
/// `SendInput` call (never typing onto `"Default"`), and maps characters via the foreground
/// window's keyboard layout (`GetKeyboardLayout` + `VkKeyScanExW`) with Unicode fallback.
pub fn dispatch_winlogon_unlock_text_cancellable(
    text: &str,
    wake_curtain_first: bool,
    press_enter: bool,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> bool {
    #[cfg(windows)]
    {
        windows_impl::dispatch_winlogon_unlock_text_win32(
            text,
            wake_curtain_first,
            press_enter,
            &cancel,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (text, wake_curtain_first, press_enter, cancel);
        false
    }
}

/// Types an unlock PIN/password onto Windows `Winlogon` / LogonUI using hardware virtual-key +
/// scancode `SendInput` events with deliberate pacing so Windows 11 LogonUI never drops input.
pub fn dispatch_winlogon_unlock_text(text: &str, wake_curtain_first: bool, press_enter: bool) {
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _ =
        dispatch_winlogon_unlock_text_cancellable(text, wake_curtain_first, press_enter, cancel);
}

/// Win32 `VK_INSERT` (`0x2D`), an extended navigation/editing key used for universal
/// `Shift+Insert` terminal paste.
pub const VK_INSERT: u16 = 0x2D;

/// Modern standalone terminal emulators where `Ctrl+Shift+V` is the canonical paste chord.
const CTRL_SHIFT_V_TERMINAL_EXES: &[&str] = &[
    "windowsterminal.exe",
    "wt.exe",
    "alacritty.exe",
    "wezterm-gui.exe",
    "kitty.exe",
    "tabby.exe",
    "hyper.exe",
];

/// Classic Windows consoles, shells, POSIX terminals, and IDEs with integrated terminals where
/// `Shift+Insert` pastes cleanly without colliding with editor shortcuts (e.g. VS Code `Ctrl+Shift+V`).
const SHIFT_INSERT_TERMINAL_EXES: &[&str] = &[
    "conhost.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "mintty.exe",
    "wsl.exe",
    "putty.exe",
    "code.exe",
    "code - insiders.exe",
    "cursor.exe",
    "windsurf.exe",
    "idea64.exe",
    "clion64.exe",
    "pycharm64.exe",
    "devenv.exe",
    "zed.exe",
];

fn normalized_exe_leaf(exe_name: &str) -> Option<String> {
    let trimmed = exe_name.trim();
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

/// Returns `true` when `exe_name` (either a bare filename like `"WindowsTerminal.exe"` or a full
/// path like `"C:\\Windows\\System32\\cmd.exe"`) identifies a Windows terminal or IDE terminal host.
pub fn is_terminal_process_name(exe_name: &str) -> bool {
    let Some(lower) = normalized_exe_leaf(exe_name) else {
        return false;
    };
    CTRL_SHIFT_V_TERMINAL_EXES.contains(&lower.as_str())
        || SHIFT_INSERT_TERMINAL_EXES.contains(&lower.as_str())
}

/// Paste chord used by Windows transient-clipboard multiline terminal paste.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalPasteShortcut {
    /// `Shift+Insert` — universal across conhost, cmd, PowerShell, mintty, PuTTY, and IDEs.
    ShiftInsert,
    /// `Ctrl+Shift+V` — standard paste chord for modern GPU/Electron terminal emulators.
    CtrlShiftV,
}

impl TerminalPasteShortcut {
    /// Returns the translated Win32 key chord for this paste shortcut.
    pub fn paste_chord(self) -> TranslatedKeyChord {
        match self {
            Self::ShiftInsert => TranslatedKeyChord {
                modifiers: vec![vk::LSHIFT],
                key: VK_INSERT,
                is_extended: true,
            },
            Self::CtrlShiftV => TranslatedKeyChord {
                modifiers: vec![vk::LCONTROL, vk::LSHIFT],
                key: b'V' as u16,
                is_extended: false,
            },
        }
    }
}

/// Pure routing decision produced by `plan_text_commit(...)` for `InputEvent::TextCommit`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextCommitPlan {
    /// Empty string — no-op.
    Empty,
    /// Direct UTF-16 `KEYEVENTF_UNICODE` injection (zero clipboard pollution).
    UnicodeSendInput { text: String },
    /// Atomic transient clipboard paste (`CF_UNICODETEXT` + history-exclusion markers + paste
    /// shortcut + delayed restore when clipboard sequence is unchanged). Never injects raw
    /// `\x1b[200~` escape bytes and never auto-appends Enter.
    TransientClipboardPaste {
        text: String,
        shortcut: TerminalPasteShortcut,
    },
}

/// Normalizes CRLF (`\r\n`) and standalone CR (`\r`) to LF (`\n`) without ever appending
/// a trailing newline or Enter.
pub fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Plans how `InputEvent::TextCommit` should be injected on Windows:
/// - Multiline text (`\n` / `\r`) with `bracketed_paste_if_multiline == true` targeting a
///   recognized terminal/IDE routes through `TransientClipboardPaste` (normalizing `\r\n`/`\r`
///   to `\n`, never injecting raw `\x1b[200~` escape bytes and never auto-appending Enter).
/// - Single-line text, `bracketed_paste_if_multiline == false`, and ordinary non-terminal editors
///   stay on direct UTF-16 `KEYEVENTF_UNICODE` (`UnicodeSendInput`) with zero clipboard touch.
pub fn plan_text_commit(
    text: &str,
    bracketed_paste_if_multiline: bool,
    foreground_process_name: Option<&str>,
) -> TextCommitPlan {
    if text.is_empty() {
        return TextCommitPlan::Empty;
    }
    let normalized = normalize_newlines(text);
    let is_multiline = text.contains('\n') || text.contains('\r');
    if bracketed_paste_if_multiline
        && is_multiline
        && let Some(proc_name) = foreground_process_name
        && let Some(lower) = normalized_exe_leaf(proc_name)
    {
        if CTRL_SHIFT_V_TERMINAL_EXES.contains(&lower.as_str()) {
            return TextCommitPlan::TransientClipboardPaste {
                text: normalized,
                shortcut: TerminalPasteShortcut::CtrlShiftV,
            };
        }
        if SHIFT_INSERT_TERMINAL_EXES.contains(&lower.as_str()) {
            return TextCommitPlan::TransientClipboardPaste {
                text: normalized,
                shortcut: TerminalPasteShortcut::ShiftInsert,
            };
        }
    }
    TextCommitPlan::UnicodeSendInput { text: normalized }
}

/// Pure guard ensuring saved clipboard contents are only restored if no external copy changed
/// Win32 `GetClipboardSequenceNumber()` during the 180ms transient paste window.
pub fn should_restore_clipboard_seq(current_seq: u32, expected_seq: u32) -> bool {
    current_seq == expected_seq
}

/// Encodes a UTF-8 string into UTF-16 code units suitable for Win32 `KEYEVENTF_UNICODE`.
/// Normalizes `\r\n` and `\r` to `\n` and never appends trailing newlines on its own.
pub fn encode_unicode_units(text: &str) -> Vec<u16> {
    let normalized = normalize_newlines(text);
    normalized.encode_utf16().collect()
}

/// Normalizes CRLF and lone CR newlines to `\n` for safe multiline terminal clipboard paste.
pub fn normalize_multiline_paste_text(text: &str) -> String {
    normalize_newlines(text)
}

/// Pure-Rust transient clipboard paste coordinator shared by tests and paste sequencing.
///
/// Restores `prior` ONLY if `current_clipboard_seq()` still equals `seq_after_write` after
/// sending the paste shortcut and waiting briefly, ensuring we never echo pasted commands or
/// clobber a user/application clipboard write that raced during the paste window.
pub fn run_transient_clipboard_paste_sequence<T, S, W, P, D, Q, R>(
    normalized_text: &str,
    snapshot_prior: S,
    write_transient: W,
    send_paste_shortcut: P,
    wait_before_restore: D,
    current_clipboard_seq: Q,
    restore_prior: R,
) -> bool
where
    S: FnOnce() -> Option<T>,
    W: FnOnce(&str) -> anyhow::Result<u32>,
    P: FnOnce(),
    D: FnOnce(),
    Q: FnOnce() -> u32,
    R: FnOnce(T),
{
    let prior = snapshot_prior();
    let Ok(seq_after_write) = write_transient(normalized_text) else {
        return false;
    };
    send_paste_shortcut();
    wait_before_restore();
    if should_restore_clipboard_seq(current_clipboard_seq(), seq_after_write)
        && let Some(saved) = prior
    {
        restore_prior(saved);
    }
    true
}

/// Returns `Some(is_key_down)` when `event` is a Windows Secure Attention Sequence
/// (`Ctrl+Alt+Del` / `Ctrl+Alt+Backspace`) key chord that must invoke `SendSAS` instead of
/// injecting a raw Delete key event.
pub fn intercept_sas_key(event: &InputEvent) -> Option<bool> {
    match event {
        InputEvent::Key {
            mac_keycode,
            modifiers,
            down,
        } if crate::lock_screen::is_sas_key_chord(*mac_keycode, *modifiers) => Some(*down),
        _ => None,
    }
}

/// Returns the current Win32 desktop cursor position `(x, y)` in pixels (`None` on non-Windows).
pub fn current_cursor_screen_pos() -> Option<(i32, i32)> {
    #[cfg(windows)]
    {
        windows_impl::current_cursor_pos()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Resets the process-global Win32 virtual cursor cache (no-op on non-Windows).
pub fn reset_global_virtual_cursor() {
    #[cfg(windows)]
    {
        windows_impl::reset_virtual_cursor_win32();
    }
}

/// Dispatches one Vela `InputEvent` using Win32 `SendInput` (no-op on non-Windows).
/// Intercepts `Ctrl+Alt+Del` SAS chords on `down == true` via `lock_screen::trigger_secure_attention_sequence`.
pub fn dispatch_input_event(event: &InputEvent, monitor_bounds: (i32, i32, i32, i32)) {
    #[cfg(windows)]
    {
        windows_impl::with_fallback_cursor_state(|vc, acc| {
            let _ = dispatch_input_event_with_state_and_geometry(
                event,
                monitor_bounds,
                vc,
                acc,
                None,
                true,
            );
        });
    }
    #[cfg(not(windows))]
    {
        let mut local_cursor = VirtualCursorState::new();
        let mut local_acc = RelativeMouseAccumulator::new();
        let _ = dispatch_input_event_with_state_and_geometry(
            event,
            monitor_bounds,
            &mut local_cursor,
            &mut local_acc,
            None,
            true,
        );
    }
}

/// Dispatches one Vela `InputEvent` using an optional immutable [`crate::display::DisplayGeometrySnapshot`].
pub fn dispatch_input_event_with_geometry(
    event: &InputEvent,
    monitor_bounds: (i32, i32, i32, i32),
    geometry: Option<&crate::display::DisplayGeometrySnapshot>,
) {
    #[cfg(windows)]
    {
        windows_impl::with_fallback_cursor_state(|vc, acc| {
            let _ = dispatch_input_event_with_state_and_geometry(
                event,
                monitor_bounds,
                vc,
                acc,
                geometry,
                true,
            );
        });
    }
    #[cfg(not(windows))]
    {
        let mut local_cursor = VirtualCursorState::new();
        let mut local_acc = RelativeMouseAccumulator::new();
        let _ = dispatch_input_event_with_state_and_geometry(
            event,
            monitor_bounds,
            &mut local_cursor,
            &mut local_acc,
            geometry,
            true,
        );
    }
}

/// Dispatches one Vela `InputEvent` while maintaining `virtual_cursor` and returning the resolved
/// target desktop pixel coordinate for pointer-moving events.
pub fn dispatch_input_event_with_cursor(
    event: &InputEvent,
    monitor_bounds: (i32, i32, i32, i32),
    virtual_cursor: &mut VirtualCursorState,
) -> Option<(i32, i32)> {
    dispatch_input_event_with_cursor_and_geometry(event, monitor_bounds, virtual_cursor, None)
}

/// Dispatches a `PointerDelta` using dual-mode resolution (`RelativeGame` pure `MOUSEEVENTF_MOVE`
/// vs `DesktopAbsolute` DPI-scaled `SetCursorPos` / `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`).
#[allow(clippy::too_many_arguments)]
pub fn dispatch_pointer_delta_dual_mode(
    dx: f64,
    dy: f64,
    explicit_raw_relative: bool,
    os_cursor_hidden: bool,
    monitor_bounds: (i32, i32, i32, i32),
    virtual_cursor: &mut VirtualCursorState,
    relative_acc: &mut RelativeMouseAccumulator,
    geometry: Option<&crate::display::DisplayGeometrySnapshot>,
) -> (Option<(i32, i32)>, PointerDeltaMode) {
    dispatch_pointer_delta_dual_mode_with_logical(
        dx,
        dy,
        explicit_raw_relative,
        os_cursor_hidden,
        monitor_bounds,
        virtual_cursor,
        relative_acc,
        geometry,
        true,
    )
}

/// Capability-aware dual-mode `PointerDelta` dispatcher using the caller's single authoritative
/// `virtual_cursor` and `relative_acc` (zero duplicate global/worker cursor state).
#[allow(clippy::too_many_arguments)]
pub fn dispatch_pointer_delta_dual_mode_with_logical(
    dx: f64,
    dy: f64,
    explicit_raw_relative: bool,
    os_cursor_hidden: bool,
    monitor_bounds: (i32, i32, i32, i32),
    virtual_cursor: &mut VirtualCursorState,
    relative_acc: &mut RelativeMouseAccumulator,
    geometry: Option<&crate::display::DisplayGeometrySnapshot>,
    logical_delta_mode: bool,
) -> (Option<(i32, i32)>, PointerDeltaMode) {
    #[cfg(windows)]
    {
        windows_impl::dispatch_pointer_delta_win32(
            dx,
            dy,
            explicit_raw_relative,
            os_cursor_hidden,
            monitor_bounds,
            virtual_cursor,
            relative_acc,
            geometry,
            logical_delta_mode,
        )
    }
    #[cfg(not(windows))]
    {
        let (_, target_px, mode) = plan_pointer_delta_dispatch_with_mode(
            dx,
            dy,
            explicit_raw_relative,
            os_cursor_hidden,
            false,
            None,
            monitor_bounds,
            geometry,
            logical_delta_mode,
            virtual_cursor,
            relative_acc,
            Instant::now(),
        );
        (target_px, mode)
    }
}

/// Dispatches one Vela `InputEvent` using both `virtual_cursor` and an optional immutable
/// [`crate::display::DisplayGeometrySnapshot`], returning the resolved target pixel coordinate.
pub fn dispatch_input_event_with_cursor_and_geometry(
    event: &InputEvent,
    monitor_bounds: (i32, i32, i32, i32),
    virtual_cursor: &mut VirtualCursorState,
    geometry: Option<&crate::display::DisplayGeometrySnapshot>,
) -> Option<(i32, i32)> {
    let mut local_acc = RelativeMouseAccumulator::new();
    dispatch_input_event_with_state_and_geometry(
        event,
        monitor_bounds,
        virtual_cursor,
        &mut local_acc,
        geometry,
        true,
    )
}

fn dispatch_input_event_with_state_and_geometry(
    event: &InputEvent,
    monitor_bounds: (i32, i32, i32, i32),
    virtual_cursor: &mut VirtualCursorState,
    relative_acc: &mut RelativeMouseAccumulator,
    geometry: Option<&crate::display::DisplayGeometrySnapshot>,
    logical_delta_mode: bool,
) -> Option<(i32, i32)> {
    if let Some(down) = intercept_sas_key(event) {
        if down && let Err(err) = crate::lock_screen::trigger_secure_attention_sequence() {
            tracing::warn!("Windows SendSAS trigger failed: {err:#}");
        }
        return None;
    }
    #[cfg(windows)]
    {
        windows_impl::dispatch_win32(
            event,
            monitor_bounds,
            virtual_cursor,
            relative_acc,
            geometry,
            logical_delta_mode,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = relative_acc;
        let effective_bounds = geometry
            .map(|g| g.capture_rect_px.to_tuple())
            .unwrap_or(monitor_bounds);
        let now = Instant::now();
        match event {
            InputEvent::PointerMove { x_norm, y_norm } => {
                let (ax, ay) = norm_to_abs_f64(*x_norm, *y_norm, effective_bounds);
                Some(virtual_cursor.sync_absolute(ax, ay, effective_bounds, now))
            }
            InputEvent::PointerDelta { dx, dy } => {
                let (sx, sy) = desktop_delta_scale_xy(geometry, logical_delta_mode);
                let (pt, _) = virtual_cursor.apply_delta_f64(
                    None,
                    f64::from(*dx) * sx,
                    f64::from(*dy) * sy,
                    effective_bounds,
                    now,
                );
                Some(pt)
            }
            InputEvent::PointerButton {
                x_norm,
                y_norm,
                use_current_pos,
                ..
            } => {
                if !use_current_pos {
                    let (ax, ay) = norm_to_abs_f64(*x_norm, *y_norm, effective_bounds);
                    Some(virtual_cursor.sync_absolute(ax, ay, effective_bounds, now))
                } else {
                    plan_use_current_pos_button_anchor(virtual_cursor, None, effective_bounds, now)
                }
            }
            InputEvent::SemanticTap { x_norm, y_norm }
            | InputEvent::ConfirmFocusBorrow { x_norm, y_norm, .. } => {
                let (ax, ay) = norm_to_abs_f64(*x_norm, *y_norm, effective_bounds);
                Some(virtual_cursor.sync_absolute(ax, ay, effective_bounds, now))
            }
            _ => None,
        }
    }
}

/// Dispatches one 24-byte binary `FastInputPacket` (`UniStreamKind::FastInput = 0x05`) directly
/// to Win32 `SendInput` or native Win32 Pen `InjectSyntheticPointerInput`.
pub fn dispatch_fast_input(pkt: &FastInputPacket, monitor_bounds: (i32, i32, i32, i32)) {
    #[cfg(windows)]
    {
        windows_impl::with_fallback_cursor_state(|vc, acc| {
            let _ = dispatch_fast_input_with_state_and_geometry(
                pkt,
                monitor_bounds,
                vc,
                acc,
                None,
                true,
            );
        });
    }
    #[cfg(not(windows))]
    {
        let mut local_cursor = VirtualCursorState::new();
        let mut local_acc = RelativeMouseAccumulator::new();
        let _ = dispatch_fast_input_with_state_and_geometry(
            pkt,
            monitor_bounds,
            &mut local_cursor,
            &mut local_acc,
            None,
            true,
        );
    }
}

/// Dispatches one `FastInputPacket` using an optional immutable [`crate::display::DisplayGeometrySnapshot`].
pub fn dispatch_fast_input_with_geometry(
    pkt: &FastInputPacket,
    monitor_bounds: (i32, i32, i32, i32),
    geometry: Option<&crate::display::DisplayGeometrySnapshot>,
) {
    #[cfg(windows)]
    {
        windows_impl::with_fallback_cursor_state(|vc, acc| {
            let _ = dispatch_fast_input_with_state_and_geometry(
                pkt,
                monitor_bounds,
                vc,
                acc,
                geometry,
                true,
            );
        });
    }
    #[cfg(not(windows))]
    {
        let mut local_cursor = VirtualCursorState::new();
        let mut local_acc = RelativeMouseAccumulator::new();
        let _ = dispatch_fast_input_with_state_and_geometry(
            pkt,
            monitor_bounds,
            &mut local_cursor,
            &mut local_acc,
            geometry,
            true,
        );
    }
}

/// Dispatches one 24-byte binary `FastInputPacket` while maintaining `virtual_cursor` and
/// returning the resolved target desktop pixel coordinate for pointer/stylus packets.
pub fn dispatch_fast_input_with_cursor(
    pkt: &FastInputPacket,
    monitor_bounds: (i32, i32, i32, i32),
    virtual_cursor: &mut VirtualCursorState,
) -> Option<(i32, i32)> {
    dispatch_fast_input_with_cursor_and_geometry(pkt, monitor_bounds, virtual_cursor, None)
}

/// Dispatches one `FastInputPacket` using both `virtual_cursor` and an optional immutable
/// [`crate::display::DisplayGeometrySnapshot`].
pub fn dispatch_fast_input_with_cursor_and_geometry(
    pkt: &FastInputPacket,
    monitor_bounds: (i32, i32, i32, i32),
    virtual_cursor: &mut VirtualCursorState,
    geometry: Option<&crate::display::DisplayGeometrySnapshot>,
) -> Option<(i32, i32)> {
    let mut local_rel = RelativeMouseAccumulator::new();
    dispatch_fast_input_with_state_and_geometry(
        pkt,
        monitor_bounds,
        virtual_cursor,
        &mut local_rel,
        geometry,
        true,
    )
}

fn dispatch_fast_input_with_state_and_geometry(
    pkt: &FastInputPacket,
    monitor_bounds: (i32, i32, i32, i32),
    virtual_cursor: &mut VirtualCursorState,
    relative_acc: &mut RelativeMouseAccumulator,
    geometry: Option<&crate::display::DisplayGeometrySnapshot>,
    logical_delta_mode: bool,
) -> Option<(i32, i32)> {
    let Ok(op) = pkt.op_kind() else {
        return None;
    };
    match op {
        FastInputOp::PointerMove => dispatch_input_event_with_state_and_geometry(
            &InputEvent::PointerMove {
                x_norm: pkt.f0,
                y_norm: pkt.f1,
            },
            monitor_bounds,
            virtual_cursor,
            relative_acc,
            geometry,
            logical_delta_mode,
        ),
        FastInputOp::PointerDelta => {
            let raw_relative = (pkt.flags & POINTER_DELTA_FLAG_RAW_RELATIVE) != 0;
            let os_cursor_hidden = crate::cursor::last_observed_os_cursor_hidden();
            let (target_px, _) = dispatch_pointer_delta_dual_mode_with_logical(
                f64::from(pkt.f0),
                f64::from(pkt.f1),
                raw_relative,
                os_cursor_hidden,
                monitor_bounds,
                virtual_cursor,
                relative_acc,
                geometry,
                logical_delta_mode,
            );
            target_px
        }
        FastInputOp::Scroll => {
            let _ = dispatch_input_event_with_state_and_geometry(
                &InputEvent::Scroll {
                    x_norm: pkt.f0,
                    y_norm: pkt.f1,
                    dx: pkt.f2,
                    dy: pkt.f3,
                    phase: ScrollPhase::Changed,
                },
                monitor_bounds,
                virtual_cursor,
                relative_acc,
                geometry,
                logical_delta_mode,
            );
            None
        }
        FastInputOp::Stylus => {
            #[cfg(windows)]
            {
                windows_impl::dispatch_stylus_win32(pkt, monitor_bounds, virtual_cursor, geometry)
            }
            #[cfg(not(windows))]
            {
                let effective_bounds = geometry
                    .map(|g| g.capture_rect_px.to_tuple())
                    .unwrap_or(monitor_bounds);
                let p = match geometry {
                    Some(g) => map_stylus_to_pen_params_with_geometry(pkt, g),
                    None => map_stylus_to_pen_params(pkt, monitor_bounds),
                };
                Some(virtual_cursor.sync_absolute(
                    f64::from(p.screen_x),
                    f64::from(p.screen_y),
                    effective_bounds,
                    Instant::now(),
                ))
            }
        }
        FastInputOp::GamepadState => {
            let _ = vela_protocol::GamepadState::from_fast_packet(pkt);
            None
        }
        FastInputOp::PointerButton => pkt.decode_pointer_button().and_then(|ev| {
            dispatch_input_event_with_state_and_geometry(
                &ev,
                monitor_bounds,
                virtual_cursor,
                relative_acc,
                geometry,
                logical_delta_mode,
            )
        }),
        FastInputOp::Key => pkt.decode_key().and_then(|ev| {
            dispatch_input_event_with_state_and_geometry(
                &ev,
                monitor_bounds,
                virtual_cursor,
                relative_acc,
                geometry,
                logical_delta_mode,
            )
        }),
    }
}

/// Dispatches `SwitchSpace` (`Ctrl+Win+Left` / `Ctrl+Win+Right`) via Win32 `SendInput`.
/// Uses a brief modifier settling interval so Windows 11 Explorer reliably catches the shell
/// Virtual Desktop hotkey without dropping the arrow key or triggering a stray Start Menu open.
pub fn dispatch_switch_space(direction: i8) {
    if let Some(chord) = switch_space_chord(direction) {
        send_translated_shell_chord_tap(&chord);
    }
}

/// Dispatches `PinchZoom` (`Ctrl+=` / `Ctrl+-`) via Win32 `SendInput`.
pub fn dispatch_pinch_zoom(scale_delta: f32) {
    if let Some(chord) = pinch_zoom_chord(scale_delta) {
        send_translated_chord_tap(&chord);
    }
}

/// Sends a full press+release chord (modifiers down -> key down -> key up -> modifiers up).
pub fn send_translated_chord_tap(chord: &TranslatedKeyChord) {
    #[cfg(windows)]
    {
        windows_impl::send_chord_tap(chord);
    }
    #[cfg(not(windows))]
    {
        let _ = chord;
    }
}

/// Sends a shell-level shortcut chord with short modifier settling delays between modifier down,
/// primary key tap, and modifier release (reliable for Windows 11 Explorer `Ctrl+Win+Arrow`).
pub fn send_translated_shell_chord_tap(chord: &TranslatedKeyChord) {
    #[cfg(windows)]
    {
        windows_impl::send_spaced_chord_tap(chord, std::time::Duration::from_millis(12));
    }
    #[cfg(not(windows))]
    {
        let _ = chord;
    }
}

/// Translates `InputEvent::Key` cleanly for callers/tests.
pub fn translate_input_key(mac_keycode: u16, modifiers: u32) -> Option<TranslatedKeyChord> {
    translate_key_chord(mac_keycode, modifiers)
}

#[cfg(windows)]
mod windows_impl {
    use super::{
        DesktopAttachCache, HeldPointerStateTracker, KeyAction, KeyboardStateTracker,
        PlannedMouseMove, PointerDeltaMode, PointerReleaseAction, RelativeMouseAccumulator,
        TerminalPasteShortcut, TextCommitPlan, UnlockCharPlan, UnlockInjectionOp,
        VirtualCursorState, WINLOGON_CHAR_SLEEP, WINLOGON_CLEAR_STEP_SLEEP,
        WINLOGON_POST_CLEAR_SLEEP, WINLOGON_PRE_ENTER_SLEEP, WINLOGON_WAKE_MAX_SLEEP,
        WINLOGON_WAKE_MIN_SETTLE, encode_unicode_units, is_cursor_clipped_to_foreground_window,
        map_norm_to_virtual_desktop, map_screen_px_to_virtual_desktop, map_stylus_to_pen_params,
        map_stylus_to_pen_params_with_geometry, norm_to_abs_f64,
        plan_pointer_delta_dispatch_with_mode, plan_text_commit,
        plan_use_current_pos_button_anchor, record_send_input_uipi_drop,
        run_winlogon_unlock_sequence_with_readiness,
    };
    use crate::keymap::{TranslatedKeyChord, is_extended_vk, vk};
    use crate::lock_screen::DesktopSwitchPolicy;
    use std::cell::{Cell, RefCell};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use vela_protocol::{FastInputPacket, InputEvent, MouseButton};
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, GlobalFree, HANDLE, HGLOBAL, POINT, RECT,
    };
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
        GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
        RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };
    use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::Controls::{
        CreateSyntheticPointerDevice, HSYNTHETICPOINTERDEVICE, POINTER_FEEDBACK_DEFAULT,
        POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardLayout, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS,
        KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC,
        MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
        MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
        MOUSEINPUT, MapVirtualKeyExW, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VkKeyScanExW,
    };
    use windows::Win32::UI::Input::Pointer::{
        InjectSyntheticPointerInput, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT,
        POINTER_FLAG_INRANGE, POINTER_FLAG_NONE, POINTER_FLAG_UP, POINTER_FLAG_UPDATE,
        POINTER_INFO, POINTER_PEN_INFO,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GUITHREADINFO, GetClipCursor, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo,
        GetSystemMetrics, GetWindowRect, GetWindowThreadProcessId, PEN_FLAG_BARREL,
        PEN_FLAG_ERASER, PEN_FLAG_INVERTED, PEN_FLAG_NONE, PEN_MASK_PRESSURE, PEN_MASK_TILT_X,
        PEN_MASK_TILT_Y, PT_PEN, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN, SetCursorPos,
    };
    use windows_core::{PCWSTR, PWSTR};

    struct SyntheticPenState {
        device_raw: isize,
        init_attempted: bool,
        tracker: HeldPointerStateTracker,
    }

    static PEN_STATE: OnceLock<Mutex<SyntheticPenState>> = OnceLock::new();
    static KEYBOARD_STATE: OnceLock<Mutex<KeyboardStateTracker>> = OnceLock::new();

    fn pen_state() -> &'static Mutex<SyntheticPenState> {
        PEN_STATE.get_or_init(|| {
            Mutex::new(SyntheticPenState {
                device_raw: 0,
                init_attempted: false,
                tracker: HeldPointerStateTracker::new(),
            })
        })
    }

    fn keyboard_state() -> &'static Mutex<KeyboardStateTracker> {
        KEYBOARD_STATE.get_or_init(|| Mutex::new(KeyboardStateTracker::new()))
    }

    static FALLBACK_CURSOR_ACC_STATE: OnceLock<
        Mutex<(VirtualCursorState, RelativeMouseAccumulator)>,
    > = OnceLock::new();
    static RELATIVE_MODE_ACTIVE: AtomicBool = AtomicBool::new(false);
    static HELD_MOUSE_BUTTON_ACTIVE: AtomicBool = AtomicBool::new(false);

    thread_local! {
        static THREAD_DESKTOP_CACHE: RefCell<DesktopAttachCache> = const { RefCell::new(DesktopAttachCache::new()) };
        static THREAD_DESKTOP_EPOCH: Cell<u64> = const { Cell::new(0) };
        static THREAD_DESKTOP_POLICY: Cell<DesktopSwitchPolicy> = const { Cell::new(DesktopSwitchPolicy::AnyActiveInput) };
    }

    pub fn set_thread_desktop_context(epoch: u64, policy: DesktopSwitchPolicy) {
        THREAD_DESKTOP_EPOCH.with(|cell| cell.set(epoch));
        THREAD_DESKTOP_POLICY.with(|cell| cell.set(policy));
    }

    fn invalidate_thread_desktop_cache() {
        THREAD_DESKTOP_CACHE.with(|cache| cache.borrow_mut().invalidate());
    }

    pub fn set_relative_mode_active_win32(active: bool) {
        RELATIVE_MODE_ACTIVE.store(active, Ordering::Relaxed);
    }

    fn fallback_cursor_acc_state() -> &'static Mutex<(VirtualCursorState, RelativeMouseAccumulator)>
    {
        FALLBACK_CURSOR_ACC_STATE.get_or_init(|| {
            Mutex::new((VirtualCursorState::new(), RelativeMouseAccumulator::new()))
        })
    }

    pub fn with_fallback_cursor_state<R, F>(f: F) -> R
    where
        F: FnOnce(&mut VirtualCursorState, &mut RelativeMouseAccumulator) -> R,
    {
        match fallback_cursor_acc_state().lock() {
            Ok(mut g) => {
                let (vc, acc) = &mut *g;
                f(vc, acc)
            }
            Err(poisoned) => {
                let mut g = poisoned.into_inner();
                let (vc, acc) = &mut *g;
                f(vc, acc)
            }
        }
    }

    pub fn reset_virtual_cursor_win32() {
        if let Ok(mut g) = fallback_cursor_acc_state().lock() {
            g.0.reset();
            g.1.reset();
        }
        RELATIVE_MODE_ACTIVE.store(false, Ordering::Relaxed);
    }

    #[inline]
    fn has_held_mouse_button_win32() -> bool {
        HELD_MOUSE_BUTTON_ACTIVE.load(Ordering::Relaxed)
    }

    fn send_key_actions(actions: &[KeyAction]) {
        if actions.is_empty() {
            return;
        }
        let seq: Vec<INPUT> = actions
            .iter()
            .map(|a| vk_input(a.vk, a.key_up, a.is_extended))
            .collect();
        send_inputs(&seq);
    }

    pub fn release_all_keys_win32() {
        let key_actions = keyboard_state()
            .lock()
            .map(|mut tracker| tracker.release_all())
            .unwrap_or_default();
        send_key_actions(&key_actions);

        let (device_raw, pointer_actions) = pen_state()
            .lock()
            .map(|mut state| {
                let actions = state.tracker.release_all();
                HELD_MOUSE_BUTTON_ACTIVE
                    .store(state.tracker.has_held_mouse_button(), Ordering::Relaxed);
                (state.device_raw, actions)
            })
            .unwrap_or((0, Vec::new()));

        if pointer_actions.is_empty() {
            return;
        }

        let mut mouse_ups = Vec::new();
        for action in pointer_actions {
            match action {
                PointerReleaseAction::MouseButtonUp(MouseButton::Left)
                | PointerReleaseAction::FallbackPenMouseLeftUp => {
                    mouse_ups.push(mouse_input(0, 0, 0, MOUSEEVENTF_LEFTUP));
                }
                PointerReleaseAction::MouseButtonUp(MouseButton::Right) => {
                    mouse_ups.push(mouse_input(0, 0, 0, MOUSEEVENTF_RIGHTUP));
                }
                PointerReleaseAction::MouseButtonUp(MouseButton::Middle) => {
                    mouse_ups.push(mouse_input(0, 0, 0, MOUSEEVENTF_MIDDLEUP));
                }
                PointerReleaseAction::SyntheticPenUp {
                    screen_x,
                    screen_y,
                    was_in_contact,
                    ..
                } => {
                    if device_raw != 0 && ensure_input_desktop_if_system() {
                        let ptr_flags = if was_in_contact {
                            POINTER_FLAG_UP
                        } else {
                            POINTER_FLAG_UPDATE
                        };
                        let info = POINTER_TYPE_INFO {
                            r#type: PT_PEN,
                            Anonymous: POINTER_TYPE_INFO_0 {
                                penInfo: POINTER_PEN_INFO {
                                    pointerInfo: POINTER_INFO {
                                        pointerType: PT_PEN,
                                        pointerId: 1,
                                        pointerFlags: ptr_flags,
                                        ptPixelLocation: POINT {
                                            x: screen_x,
                                            y: screen_y,
                                        },
                                        ..Default::default()
                                    },
                                    penFlags: PEN_FLAG_NONE,
                                    penMask: PEN_MASK_PRESSURE | PEN_MASK_TILT_X | PEN_MASK_TILT_Y,
                                    pressure: 0,
                                    rotation: 0,
                                    tiltX: 0,
                                    tiltY: 0,
                                },
                            },
                        };
                        let dev = HSYNTHETICPOINTERDEVICE(device_raw as *mut core::ffi::c_void);
                        unsafe {
                            let _ = InjectSyntheticPointerInput(dev, &[info]);
                        }
                    }
                }
            }
        }
        send_inputs(&mouse_ups);
    }

    pub fn set_key_translation_mode_win32(mode: super::KeyTranslationMode) {
        if let Ok(mut tracker) = keyboard_state().lock() {
            tracker.set_translation_mode(mode);
        }
    }

    fn virtual_desktop_rect() -> (i32, i32, i32, i32) {
        unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
            )
        }
    }

    fn ensure_input_desktop_if_system() -> bool {
        if !crate::service::is_running_as_system() {
            return true;
        }
        let epoch = THREAD_DESKTOP_EPOCH.with(Cell::get);
        let policy = THREAD_DESKTOP_POLICY.with(Cell::get);
        let now = Instant::now();
        // Always live-verify `WinlogonOnly` against the active input desktop (using the zero-handle
        // fast-path in `ThreadDesktopCache`) so Winlogon keystrokes/clicks can NEVER spill onto
        // `"Default"` if the desktop unlocked milliseconds before the 350ms monitor tick.
        if policy == DesktopSwitchPolicy::WinlogonOnly {
            return match crate::lock_screen::switch_current_thread_to_desktop_with_policy_result(
                policy,
            ) {
                Ok(_) => {
                    THREAD_DESKTOP_CACHE.with(|cache| {
                        cache
                            .borrow_mut()
                            .record_result_for_policy(epoch, policy, true, now)
                    });
                    true
                }
                Err(err) => {
                    THREAD_DESKTOP_CACHE.with(|cache| {
                        cache
                            .borrow_mut()
                            .record_result_for_policy(epoch, policy, false, now)
                    });
                    tracing::debug!(
                        "Refusing Win32 WinlogonOnly input injection on policy mismatch: {err}"
                    );
                    false
                }
            };
        }
        let (already_attached, should_attempt) = THREAD_DESKTOP_CACHE.with(|cache| {
            let c = cache.borrow();
            (
                c.is_attached_for_policy(epoch, policy, now),
                c.should_attempt_for_policy(epoch, policy, now),
            )
        });
        if already_attached {
            return true;
        }
        if !should_attempt {
            return false;
        }
        match crate::lock_screen::switch_current_thread_to_desktop_with_policy_result(policy) {
            Ok(_) => {
                THREAD_DESKTOP_CACHE.with(|cache| {
                    cache
                        .borrow_mut()
                        .record_result_for_policy(epoch, policy, true, now)
                });
                true
            }
            Err(err) => {
                THREAD_DESKTOP_CACHE.with(|cache| {
                    cache
                        .borrow_mut()
                        .record_result_for_policy(epoch, policy, false, now)
                });
                tracing::warn!(
                    "Refusing Win32 input injection after desktop switch failure ({policy:?}): {err}"
                );
                false
            }
        }
    }

    fn query_cursor_clipped_to_fg_win32(monitor_bounds: (i32, i32, i32, i32)) -> bool {
        if !ensure_input_desktop_if_system() {
            return false;
        }
        let mut clip = RECT::default();
        if unsafe { GetClipCursor(&mut clip) }.is_err() {
            return false;
        }
        let fg = unsafe { GetForegroundWindow() };
        if fg.0.is_null() {
            return false;
        }
        let mut fg_rect = RECT::default();
        if unsafe { GetWindowRect(fg, &mut fg_rect) }.is_err() {
            return false;
        }
        is_cursor_clipped_to_foreground_window(
            (clip.left, clip.top, clip.right, clip.bottom),
            (fg_rect.left, fg_rect.top, fg_rect.right, fg_rect.bottom),
            monitor_bounds,
        )
    }

    pub fn current_cursor_pos() -> Option<(i32, i32)> {
        if !ensure_input_desktop_if_system() {
            return None;
        }
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_ok() {
            Some((pt.x, pt.y))
        } else {
            None
        }
    }

    fn send_inputs(inputs: &[INPUT]) {
        if inputs.is_empty() {
            return;
        }
        if !ensure_input_desktop_if_system() {
            return;
        }
        let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
        if sent == 0 {
            let err_code = unsafe { GetLastError().0 };
            invalidate_thread_desktop_cache();
            record_send_input_uipi_drop(inputs.len(), err_code);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_pointer_delta_win32(
        dx: f64,
        dy: f64,
        explicit_raw_relative: bool,
        os_cursor_hidden: bool,
        monitor_bounds: (i32, i32, i32, i32),
        virtual_cursor: &mut VirtualCursorState,
        relative_acc: &mut RelativeMouseAccumulator,
        geometry: Option<&crate::display::DisplayGeometrySnapshot>,
        logical_delta_mode: bool,
    ) -> (Option<(i32, i32)>, PointerDeltaMode) {
        let now = Instant::now();
        let effective_bounds = geometry
            .map(|g| g.capture_rect_px.to_tuple())
            .unwrap_or(monitor_bounds);
        let clipped_to_fg = if explicit_raw_relative || os_cursor_hidden {
            false
        } else {
            query_cursor_clipped_to_fg_win32(effective_bounds)
        };
        let is_relative_preview = explicit_raw_relative || os_cursor_hidden || clipped_to_fg;
        // Bypass GetCursorPos() completely in Relative Game Mode.
        let live_pos = if is_relative_preview {
            None
        } else {
            current_cursor_pos()
        };
        let (planned, target_px, mode) = plan_pointer_delta_dispatch_with_mode(
            dx,
            dy,
            explicit_raw_relative,
            os_cursor_hidden,
            clipped_to_fg,
            live_pos,
            monitor_bounds,
            geometry,
            logical_delta_mode,
            virtual_cursor,
            relative_acc,
            now,
        );
        RELATIVE_MODE_ACTIVE.store(mode == PointerDeltaMode::RelativeGame, Ordering::Relaxed);
        match planned {
            PlannedMouseMove::RelativeMove { dx: ix, dy: iy } => {
                send_inputs(&[mouse_input(ix, iy, 0, MOUSEEVENTF_MOVE)]);
            }
            PlannedMouseMove::DesktopAbsolute { screen_x, screen_y } => {
                if !ensure_input_desktop_if_system() {
                    // Refused by desktop switch policy.
                } else if !has_held_mouse_button_win32()
                    && unsafe { SetCursorPos(screen_x, screen_y) }.is_ok()
                {
                    // Exact physical-pixel cursor placement under PerMonitorV2 (0px quantization
                    // error, immune to Win11 CursorDeadzoneJumpingSetting & corner dead-zones).
                } else {
                    // Active drag (mouse button held) or SetCursorPos fallback: inject via
                    // ceiling-safe MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK so window drag
                    // and rubber-band selection generate native WM_MOUSEMOVE drag events.
                    let (vx, vy) = match geometry {
                        Some(g) => g.screen_px_to_virtual_desktop(screen_x, screen_y),
                        None => map_screen_px_to_virtual_desktop(
                            screen_x,
                            screen_y,
                            virtual_desktop_rect(),
                        ),
                    };
                    send_inputs(&[mouse_input(
                        vx,
                        vy,
                        0,
                        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    )]);
                }
            }
            PlannedMouseMove::None => {}
        }
        (target_px, mode)
    }

    fn mouse_input(dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn vk_input(vk_code: u16, key_up: bool, extended: bool) -> INPUT {
        let scan = unsafe { MapVirtualKeyW(u32::from(vk_code), MAPVK_VK_TO_VSC) } as u16;
        let mut flags = KEYBD_EVENT_FLAGS(0);
        if key_up {
            flags |= KEYEVENTF_KEYUP;
        }
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk_code),
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn unicode_input(unit: u16, key_up: bool) -> INPUT {
        let flags = if key_up {
            KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
        } else {
            KEYEVENTF_UNICODE
        };
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: unit,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn hw_vk_input_with_hkl(vk_code: u16, key_up: bool, hkl: Option<HKL>) -> INPUT {
        let scan = unsafe { MapVirtualKeyExW(u32::from(vk_code), MAPVK_VK_TO_VSC, hkl) } as u16;
        let mut flags = KEYBD_EVENT_FLAGS(0);
        if key_up {
            flags |= KEYEVENTF_KEYUP;
        }
        if is_extended_vk(vk_code) {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk_code),
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn resolve_foreground_keyboard_layout() -> HKL {
        unsafe {
            let fg = GetForegroundWindow();
            let tid = if !fg.0.is_null() {
                GetWindowThreadProcessId(fg, None)
            } else {
                0
            };
            GetKeyboardLayout(tid)
        }
    }

    /// Sends `inputs` strictly onto the `"Winlogon"` input desktop — NEVER switching onto
    /// `"Default"`. Re-verifies active input desktop name immediately before `SendInput`.
    fn send_inputs_winlogon_only(inputs: &[INPUT]) -> bool {
        if inputs.is_empty() {
            return true;
        }
        if !crate::lock_screen::switch_current_thread_to_winlogon_desktop_only() {
            return false;
        }
        unsafe {
            let _ = SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
        }
        true
    }

    /// Returns `true` when the active Winlogon foreground thread already hosts a live text caret
    /// (indicating the credential input box is open and ready for typing without curtain wait).
    fn is_winlogon_credential_caret_ready() -> bool {
        unsafe {
            let fg = GetForegroundWindow();
            if fg.0.is_null() {
                return false;
            }
            let tid = GetWindowThreadProcessId(fg, None);
            if tid == 0 {
                return false;
            }
            let mut info = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            GetGUIThreadInfo(tid, &mut info).is_ok() && !info.hwndCaret.0.is_null()
        }
    }

    pub fn dispatch_winlogon_unlock_text_win32(
        text: &str,
        wake_curtain_first: bool,
        press_enter: bool,
        cancel: &AtomicBool,
    ) -> bool {
        run_winlogon_unlock_sequence_with_readiness(
            text,
            wake_curtain_first,
            press_enter,
            cancel,
            WINLOGON_WAKE_MIN_SETTLE,
            WINLOGON_WAKE_MAX_SLEEP,
            WINLOGON_CLEAR_STEP_SLEEP,
            WINLOGON_POST_CLEAR_SLEEP,
            WINLOGON_CHAR_SLEEP,
            WINLOGON_PRE_ENTER_SLEEP,
            crate::lock_screen::switch_current_thread_to_winlogon_desktop_only,
            is_winlogon_credential_caret_ready,
            |ch_u16| {
                let hkl = resolve_foreground_keyboard_layout();
                unsafe { VkKeyScanExW(ch_u16, hkl) }
            },
            |op| {
                let hkl = resolve_foreground_keyboard_layout();
                match op {
                    UnlockInjectionOp::TriggerSas => {
                        let _ = crate::lock_screen::trigger_secure_attention_sequence();
                    }
                    UnlockInjectionOp::TapSpace => {
                        let _ = send_inputs_winlogon_only(&[
                            hw_vk_input_with_hkl(vk::SPACE, false, Some(hkl)),
                            hw_vk_input_with_hkl(vk::SPACE, true, Some(hkl)),
                        ]);
                    }
                    UnlockInjectionOp::CtrlDown => {
                        let _ = send_inputs_winlogon_only(&[hw_vk_input_with_hkl(
                            vk::CONTROL,
                            false,
                            Some(hkl),
                        )]);
                    }
                    UnlockInjectionOp::TapA => {
                        let _ = send_inputs_winlogon_only(&[
                            hw_vk_input_with_hkl(b'A' as u16, false, Some(hkl)),
                            hw_vk_input_with_hkl(b'A' as u16, true, Some(hkl)),
                        ]);
                    }
                    UnlockInjectionOp::CtrlUp => {
                        let _ = send_inputs_winlogon_only(&[hw_vk_input_with_hkl(
                            vk::CONTROL,
                            true,
                            Some(hkl),
                        )]);
                    }
                    UnlockInjectionOp::TapBackspace => {
                        let _ = send_inputs_winlogon_only(&[
                            hw_vk_input_with_hkl(vk::BACK, false, Some(hkl)),
                            hw_vk_input_with_hkl(vk::BACK, true, Some(hkl)),
                        ]);
                    }
                    UnlockInjectionOp::TypeChar { plan, .. } => match plan {
                        UnlockCharPlan::HardwareVk(stroke) => {
                            let mut seq = Vec::with_capacity(8);
                            if stroke.ctrl {
                                seq.push(hw_vk_input_with_hkl(vk::CONTROL, false, Some(hkl)));
                            }
                            if stroke.alt {
                                seq.push(hw_vk_input_with_hkl(vk::MENU, false, Some(hkl)));
                            }
                            if stroke.shift {
                                seq.push(hw_vk_input_with_hkl(vk::SHIFT, false, Some(hkl)));
                            }
                            seq.push(hw_vk_input_with_hkl(stroke.vk, false, Some(hkl)));
                            seq.push(hw_vk_input_with_hkl(stroke.vk, true, Some(hkl)));
                            if stroke.shift {
                                seq.push(hw_vk_input_with_hkl(vk::SHIFT, true, Some(hkl)));
                            }
                            if stroke.alt {
                                seq.push(hw_vk_input_with_hkl(vk::MENU, true, Some(hkl)));
                            }
                            if stroke.ctrl {
                                seq.push(hw_vk_input_with_hkl(vk::CONTROL, true, Some(hkl)));
                            }
                            let _ = send_inputs_winlogon_only(&seq);
                        }
                        UnlockCharPlan::UnicodeUtf16(units) => {
                            let mut seq = Vec::with_capacity(units.len() * 2);
                            for unit in units {
                                seq.push(unicode_input(unit, false));
                                seq.push(unicode_input(unit, true));
                            }
                            let _ = send_inputs_winlogon_only(&seq);
                        }
                    },
                    UnlockInjectionOp::TapReturn => {
                        let _ = send_inputs_winlogon_only(&[
                            hw_vk_input_with_hkl(vk::RETURN, false, Some(hkl)),
                            hw_vk_input_with_hkl(vk::RETURN, true, Some(hkl)),
                        ]);
                    }
                }
            },
        )
    }

    pub fn send_chord_tap(chord: &TranslatedKeyChord) {
        let mut seq = Vec::with_capacity(chord.modifiers.len() * 2 + 2);
        for &m in &chord.modifiers {
            seq.push(vk_input(m, false, is_extended_vk(m)));
        }
        seq.push(vk_input(chord.key, false, chord.is_extended));
        seq.push(vk_input(chord.key, true, chord.is_extended));
        for &m in chord.modifiers.iter().rev() {
            seq.push(vk_input(m, true, is_extended_vk(m)));
        }
        send_inputs(&seq);
    }

    pub fn send_spaced_chord_tap(chord: &TranslatedKeyChord, settle: Duration) {
        let mod_downs: Vec<INPUT> = chord
            .modifiers
            .iter()
            .map(|&m| vk_input(m, false, is_extended_vk(m)))
            .collect();
        let key_tap = [
            vk_input(chord.key, false, chord.is_extended),
            vk_input(chord.key, true, chord.is_extended),
        ];
        let mod_ups: Vec<INPUT> = chord
            .modifiers
            .iter()
            .rev()
            .map(|&m| vk_input(m, true, is_extended_vk(m)))
            .collect();
        send_inputs(&mod_downs);
        std::thread::sleep(settle);
        send_inputs(&key_tap);
        std::thread::sleep(settle);
        send_inputs(&mod_ups);
    }

    pub fn dispatch_stylus_win32(
        pkt: &FastInputPacket,
        monitor_bounds: (i32, i32, i32, i32),
        virtual_cursor: &mut VirtualCursorState,
        geometry: Option<&crate::display::DisplayGeometrySnapshot>,
    ) -> Option<(i32, i32)> {
        if !ensure_input_desktop_if_system() {
            return None;
        }
        let effective_bounds = geometry
            .map(|g| g.capture_rect_px.to_tuple())
            .unwrap_or(monitor_bounds);
        let params = match geometry {
            Some(g) => map_stylus_to_pen_params_with_geometry(pkt, g),
            None => map_stylus_to_pen_params(pkt, monitor_bounds),
        };
        let synced_px = virtual_cursor.sync_absolute(
            f64::from(params.screen_x),
            f64::from(params.screen_y),
            effective_bounds,
            Instant::now(),
        );
        let Ok(mut state) = pen_state().lock() else {
            return Some(synced_px);
        };

        if !state.init_attempted {
            state.init_attempted = true;
            if let Ok(dev) =
                unsafe { CreateSyntheticPointerDevice(PT_PEN, 1, POINTER_FEEDBACK_DEFAULT) }
            {
                state.device_raw = dev.0 as isize;
            }
        }

        let was_in_contact = state.tracker.was_pen_in_contact();
        let was_in_range = state.tracker.was_pen_in_range();

        if state.device_raw != 0 {
            let now_contact = params.in_contact;
            let now_range = params.in_contact || params.in_hover;
            let mut ptr_flags = POINTER_FLAG_NONE;
            if now_contact && !was_in_contact {
                ptr_flags |= POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT;
            } else if now_contact {
                ptr_flags |= POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT;
            } else if was_in_contact {
                ptr_flags |= POINTER_FLAG_UP;
                if now_range {
                    ptr_flags |= POINTER_FLAG_INRANGE;
                }
            } else if now_range {
                ptr_flags |= POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE;
            } else if was_in_range {
                ptr_flags |= POINTER_FLAG_UPDATE;
            } else {
                return Some(synced_px);
            }

            let mut pen_flags = PEN_FLAG_NONE;
            if params.barrel {
                pen_flags |= PEN_FLAG_BARREL;
            }
            if params.eraser {
                pen_flags |= PEN_FLAG_ERASER | PEN_FLAG_INVERTED;
            }

            let info = POINTER_TYPE_INFO {
                r#type: PT_PEN,
                Anonymous: POINTER_TYPE_INFO_0 {
                    penInfo: POINTER_PEN_INFO {
                        pointerInfo: POINTER_INFO {
                            pointerType: PT_PEN,
                            pointerId: 1,
                            pointerFlags: ptr_flags,
                            ptPixelLocation: POINT {
                                x: params.screen_x,
                                y: params.screen_y,
                            },
                            ..Default::default()
                        },
                        penFlags: pen_flags,
                        penMask: PEN_MASK_PRESSURE | PEN_MASK_TILT_X | PEN_MASK_TILT_Y,
                        pressure: params.pressure,
                        rotation: 0,
                        tiltX: params.tilt_x,
                        tiltY: params.tilt_y,
                    },
                },
            };

            let dev = HSYNTHETICPOINTERDEVICE(state.device_raw as *mut core::ffi::c_void);
            let ok = unsafe { InjectSyntheticPointerInput(dev, &[info]) }.is_ok();
            state.tracker.on_stylus_state(
                params.screen_x,
                params.screen_y,
                now_contact,
                now_range,
                false,
            );
            if ok {
                return Some(synced_px);
            }
        }

        // Graceful mouse fallback if synthetic pen device is restricted by session/OS policy.
        let (vx, vy) = match geometry {
            Some(g) => g.norm_to_virtual_desktop(pkt.f0, pkt.f1),
            None => {
                map_norm_to_virtual_desktop(pkt.f0, pkt.f1, monitor_bounds, virtual_desktop_rect())
            }
        };
        let mut seq = Vec::with_capacity(2);
        seq.push(mouse_input(
            vx,
            vy,
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        ));
        if params.in_contact && !was_in_contact {
            seq.push(mouse_input(0, 0, 0, MOUSEEVENTF_LEFTDOWN));
        } else if !params.in_contact && was_in_contact {
            seq.push(mouse_input(0, 0, 0, MOUSEEVENTF_LEFTUP));
        }
        state.tracker.on_stylus_state(
            params.screen_x,
            params.screen_y,
            params.in_contact,
            params.in_contact || params.in_hover,
            true,
        );
        drop(state);
        send_inputs(&seq);
        Some(synced_px)
    }

    struct GlobalLockGuard(HGLOBAL);
    impl Drop for GlobalLockGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = GlobalUnlock(self.0);
            }
        }
    }

    pub(super) struct SavedClipboardSnapshot {
        entries: Vec<(u32, Vec<u8>)>,
    }

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn reg_format(name: &str) -> u32 {
        let w = to_wide_null(name);
        unsafe { RegisterClipboardFormatW(PCWSTR::from_raw(w.as_ptr())) }
    }

    fn open_clipboard_with_retry() -> bool {
        for attempt in 0..4 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                return true;
            }
            if attempt < 3 {
                std::thread::sleep(Duration::from_millis(8));
            }
        }
        false
    }

    fn read_hglobal_format_bytes(format: u32) -> Option<Vec<u8>> {
        if format == 0 || unsafe { IsClipboardFormatAvailable(format) }.is_err() {
            return None;
        }
        let handle = unsafe { GetClipboardData(format) }.ok()?;
        let hmem = HGLOBAL(handle.0);
        let size = unsafe { GlobalSize(hmem) };
        if size == 0 || size > 32 * 1024 * 1024 {
            return None;
        }
        let ptr = unsafe { GlobalLock(hmem) };
        if ptr.is_null() {
            return None;
        }
        let _lock = GlobalLockGuard(hmem);
        let mut out = vec![0u8; size];
        unsafe {
            std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), out.as_mut_ptr(), size);
        }
        Some(out)
    }

    fn set_hglobal_format_bytes(format: u32, bytes: &[u8]) -> bool {
        if format == 0 || bytes.is_empty() {
            return false;
        }
        let Ok(hmem) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }) else {
            return false;
        };
        let ptr = unsafe { GlobalLock(hmem) };
        if ptr.is_null() {
            unsafe {
                let _ = GlobalFree(Some(hmem));
            }
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            let _ = GlobalUnlock(hmem);
        }
        if unsafe { SetClipboardData(format, Some(HANDLE(hmem.0))) }.is_err() {
            unsafe {
                let _ = GlobalFree(Some(hmem));
            }
            return false;
        }
        true
    }

    fn set_transient_clipboard_markers() {
        let zero_dword = 0u32.to_le_bytes();
        let _ = set_hglobal_format_bytes(
            reg_format(crate::clipboard::FMT_EXCLUDE_FROM_MONITOR),
            &zero_dword,
        );
        let _ = set_hglobal_format_bytes(
            reg_format(crate::clipboard::FMT_CAN_INCLUDE_IN_HISTORY),
            &zero_dword,
        );
        let _ = set_hglobal_format_bytes(
            reg_format(crate::clipboard::FMT_CAN_UPLOAD_TO_CLOUD),
            &zero_dword,
        );
    }

    pub(super) fn foreground_process_name() -> Option<String> {
        if !ensure_input_desktop_if_system() {
            return None;
        }
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == 0 {
            return None;
        }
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
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }

    pub(super) fn clipboard_sequence_number() -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    pub(super) fn send_paste_chord_win32(shortcut: TerminalPasteShortcut) {
        let chord = shortcut.paste_chord();
        send_spaced_chord_tap(&chord, Duration::from_millis(8));
    }

    pub(super) fn swap_clipboard_with_transient_text(
        text: &str,
    ) -> Option<(SavedClipboardSnapshot, u32)> {
        if !ensure_input_desktop_if_system() {
            return None;
        }
        if !open_clipboard_with_retry() {
            return None;
        }
        let snapshot = {
            let _guard = ClipboardGuard;
            let mut entries = Vec::new();
            if unsafe { EnumClipboardFormats(0) } != 0 {
                let formats = [
                    u32::from(CF_UNICODETEXT.0),
                    u32::from(CF_DIB.0),
                    reg_format("PNG"),
                ];
                for fmt in formats {
                    if let Some(bytes) = read_hglobal_format_bytes(fmt) {
                        entries.push((fmt, bytes));
                    }
                }
            }
            if unsafe { EmptyClipboard() }.is_err() {
                return None;
            }
            let wide = to_wide_null(text);
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    wide.as_ptr().cast::<u8>(),
                    wide.len() * std::mem::size_of::<u16>(),
                )
            };
            if !set_hglobal_format_bytes(u32::from(CF_UNICODETEXT.0), bytes) {
                return None;
            }
            set_transient_clipboard_markers();
            SavedClipboardSnapshot { entries }
        };
        let expected_seq = unsafe { GetClipboardSequenceNumber() };
        Some((snapshot, expected_seq))
    }

    pub(super) fn restore_clipboard_snapshot(snapshot: &SavedClipboardSnapshot) {
        if !ensure_input_desktop_if_system() {
            return;
        }
        if !open_clipboard_with_retry() {
            return;
        }
        let _guard = ClipboardGuard;
        if unsafe { EmptyClipboard() }.is_err() {
            return;
        }
        for (fmt, bytes) in &snapshot.entries {
            let _ = set_hglobal_format_bytes(*fmt, bytes);
        }
        if !snapshot.entries.is_empty() {
            set_transient_clipboard_markers();
        }
    }

    fn send_unicode_text(text: &str) {
        let units = encode_unicode_units(text);
        if units.is_empty() {
            return;
        }
        let mut seq = Vec::with_capacity(units.len() * 2);
        for u in units {
            seq.push(unicode_input(u, false));
            seq.push(unicode_input(u, true));
        }
        send_inputs(&seq);
    }

    fn paste_with_transient_clipboard_win32(text: &str, shortcut: TerminalPasteShortcut) {
        super::global_clipboard_worker().send_transient_paste(text.to_string(), shortcut, None);
    }

    pub fn dispatch_win32(
        event: &InputEvent,
        monitor_bounds: (i32, i32, i32, i32),
        virtual_cursor: &mut VirtualCursorState,
        relative_acc: &mut RelativeMouseAccumulator,
        geometry: Option<&crate::display::DisplayGeometrySnapshot>,
        logical_delta_mode: bool,
    ) -> Option<(i32, i32)> {
        let now = Instant::now();
        let effective_bounds = geometry
            .map(|g| g.capture_rect_px.to_tuple())
            .unwrap_or(monitor_bounds);
        let map_norm = |xn: f32, yn: f32| -> (i32, i32) {
            match geometry {
                Some(g) => g.norm_to_virtual_desktop(xn, yn),
                None => {
                    map_norm_to_virtual_desktop(xn, yn, effective_bounds, virtual_desktop_rect())
                }
            }
        };
        let map_px = |px: i32, py: i32| -> (i32, i32) {
            match geometry {
                Some(g) => g.screen_px_to_virtual_desktop(px, py),
                None => map_screen_px_to_virtual_desktop(px, py, virtual_desktop_rect()),
            }
        };
        match event {
            InputEvent::PointerMove { x_norm, y_norm } => {
                let (abs_x, abs_y) = norm_to_abs_f64(*x_norm, *y_norm, effective_bounds);
                let px = virtual_cursor.sync_absolute(abs_x, abs_y, effective_bounds, now);
                let (vx, vy) = map_norm(*x_norm, *y_norm);
                send_inputs(&[mouse_input(
                    vx,
                    vy,
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                )]);
                Some(px)
            }
            InputEvent::PointerDelta { dx, dy } => {
                let os_cursor_hidden = crate::cursor::last_observed_os_cursor_hidden();
                let (target_px, _) = dispatch_pointer_delta_win32(
                    f64::from(*dx),
                    f64::from(*dy),
                    false,
                    os_cursor_hidden,
                    monitor_bounds,
                    virtual_cursor,
                    relative_acc,
                    geometry,
                    logical_delta_mode,
                );
                target_px
            }
            InputEvent::PointerButton {
                x_norm,
                y_norm,
                button,
                down,
                use_current_pos,
            } => {
                let mut seq = Vec::with_capacity(2);
                let mut target_px = None;
                if !use_current_pos {
                    let (abs_x, abs_y) = norm_to_abs_f64(*x_norm, *y_norm, effective_bounds);
                    target_px =
                        Some(virtual_cursor.sync_absolute(abs_x, abs_y, effective_bounds, now));
                    let (vx, vy) = map_norm(*x_norm, *y_norm);
                    seq.push(mouse_input(
                        vx,
                        vy,
                        0,
                        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    ));
                } else if !RELATIVE_MODE_ACTIVE.load(Ordering::Relaxed) {
                    let cur = current_cursor_pos();
                    if let Some((ax_px, ay_px)) = plan_use_current_pos_button_anchor(
                        virtual_cursor,
                        cur,
                        effective_bounds,
                        now,
                    ) {
                        target_px = Some((ax_px, ay_px));
                        let (vx, vy) = map_px(ax_px, ay_px);
                        seq.push(mouse_input(
                            vx,
                            vy,
                            0,
                            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                        ));
                    }
                }
                let btn_flag = match (button, *down) {
                    (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
                    (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
                    (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
                    (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
                    (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
                    (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
                };
                if let Ok(mut state) = pen_state().lock() {
                    state.tracker.on_mouse_button(*button, *down);
                    HELD_MOUSE_BUTTON_ACTIVE
                        .store(state.tracker.has_held_mouse_button(), Ordering::Relaxed);
                }
                seq.push(mouse_input(0, 0, 0, btn_flag));
                send_inputs(&seq);
                target_px
            }
            InputEvent::Scroll { dx, dy, .. } => {
                let mut seq = Vec::with_capacity(2);
                let v_delta = (dy * 12.0).round().clamp(-3600.0, 3600.0) as i32;
                if v_delta != 0 {
                    seq.push(mouse_input(0, 0, v_delta as u32, MOUSEEVENTF_WHEEL));
                }
                let h_delta = (-dx * 12.0).round().clamp(-3600.0, 3600.0) as i32;
                if h_delta != 0 {
                    seq.push(mouse_input(0, 0, h_delta as u32, MOUSEEVENTF_HWHEEL));
                }
                send_inputs(&seq);
                None
            }
            InputEvent::Key {
                mac_keycode,
                modifiers,
                down,
            } => {
                let actions = keyboard_state()
                    .lock()
                    .map(|mut tracker| tracker.process_key(*mac_keycode, *modifiers, *down))
                    .unwrap_or_default();
                send_key_actions(&actions);
                None
            }
            InputEvent::TextCommit {
                text,
                bracketed_paste_if_multiline,
            } => {
                let fg_proc = if *bracketed_paste_if_multiline
                    && (text.contains('\n') || text.contains('\r'))
                {
                    foreground_process_name()
                } else {
                    None
                };
                match plan_text_commit(text, *bracketed_paste_if_multiline, fg_proc.as_deref()) {
                    TextCommitPlan::Empty => {}
                    TextCommitPlan::UnicodeSendInput { text: payload } => {
                        send_unicode_text(&payload);
                    }
                    TextCommitPlan::TransientClipboardPaste {
                        text: payload,
                        shortcut,
                    } => {
                        paste_with_transient_clipboard_win32(&payload, shortcut);
                    }
                }
                None
            }
            InputEvent::SemanticTap { x_norm, y_norm } => {
                let (abs_x, abs_y) = norm_to_abs_f64(*x_norm, *y_norm, effective_bounds);
                let px = virtual_cursor.sync_absolute(abs_x, abs_y, effective_bounds, now);
                let (vx, vy) = map_norm(*x_norm, *y_norm);
                send_inputs(&[
                    mouse_input(
                        vx,
                        vy,
                        0,
                        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    ),
                    mouse_input(0, 0, 0, MOUSEEVENTF_LEFTDOWN),
                    mouse_input(0, 0, 0, MOUSEEVENTF_LEFTUP),
                ]);
                Some(px)
            }
            InputEvent::ConfirmFocusBorrow {
                x_norm,
                y_norm,
                button,
            } => {
                let (abs_x, abs_y) = norm_to_abs_f64(*x_norm, *y_norm, effective_bounds);
                let px = virtual_cursor.sync_absolute(abs_x, abs_y, effective_bounds, now);
                let (vx, vy) = map_norm(*x_norm, *y_norm);
                let (down_f, up_f) = match button {
                    MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                    MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                    MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                };
                send_inputs(&[
                    mouse_input(
                        vx,
                        vy,
                        0,
                        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    ),
                    mouse_input(0, 0, 0, down_f),
                    mouse_input(0, 0, 0, up_f),
                ]);
                Some(px)
            }
        }
    }
}

#[cfg(test)]
fn is_coalescible_fast_packet(pkt: &FastInputPacket) -> bool {
    matches!(
        pkt.op_kind(),
        Ok(FastInputOp::PointerMove | FastInputOp::PointerDelta | FastInputOp::Scroll)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn maps_normalized_coords_across_multi_monitor_virtual_desktop() {
        let vdesk = (0, 0, 3840, 1080);
        let mon = (1920, 0, 1920, 1080);
        let (x0, y0) = map_norm_to_virtual_desktop(0.0, 0.0, mon, vdesk);
        let (x1, y1) = map_norm_to_virtual_desktop(1.0, 1.0, mon, vdesk);
        let vdesk_rect = crate::display::DisplayRectPx::from_tuple(vdesk);
        assert!((32700..=32850).contains(&x0));
        assert_eq!(
            crate::display::virtual_desktop_to_screen_px_rect(x0, y0, vdesk_rect),
            (1920, 0)
        );
        assert_eq!(
            crate::display::virtual_desktop_to_screen_px_rect(x1, y1, vdesk_rect),
            (3839, 1079)
        );
    }

    #[test]
    fn encodes_chinese_and_emoji_surrogate_pairs_without_appending_newline() {
        let units = encode_unicode_units("你好🚀\r\nok");
        assert_eq!(String::from_utf16(&units).unwrap(), "你好🚀\nok");
    }

    #[test]
    fn maps_stylus_packet_to_win32_pen_pressure_and_tilt() {
        let pkt = FastInputPacket {
            op: FastInputOp::Stylus as u8,
            flags: STYLUS_FLAG_CONTACT | STYLUS_FLAG_BARREL,
            aux: 0,
            f0: 0.5,
            f1: 0.25,
            f2: 0.75,
            f3: -0.5,
            f4: 0.5,
        };
        let p = map_stylus_to_pen_params(&pkt, (1920, 0, 1920, 1080));
        assert_eq!(p.screen_x, 1920 + 960);
        assert_eq!(p.screen_y, 270);
        assert_eq!(p.pressure, 768);
        assert_eq!(p.tilt_x, -45);
        assert_eq!(p.tilt_y, 45);
        assert!(p.in_contact);
        assert!(p.barrel);
        assert!(!p.eraser);
    }

    #[test]
    fn intercepts_ctrl_alt_del_sas_chord_without_touching_normal_keys() {
        use crate::keymap::mac_modifiers;
        let ctrl_alt = mac_modifiers::CONTROL | mac_modifiers::OPTION;
        assert_eq!(
            intercept_sas_key(&InputEvent::Key {
                mac_keycode: 117,
                modifiers: ctrl_alt,
                down: true,
            }),
            Some(true)
        );
        assert_eq!(
            intercept_sas_key(&InputEvent::Key {
                mac_keycode: 117,
                modifiers: ctrl_alt,
                down: false,
            }),
            Some(false)
        );
        assert_eq!(
            intercept_sas_key(&InputEvent::Key {
                mac_keycode: 51,
                modifiers: ctrl_alt,
                down: true,
            }),
            Some(true)
        );
        assert_eq!(
            intercept_sas_key(&InputEvent::Key {
                mac_keycode: 117,
                modifiers: 0,
                down: true,
            }),
            None
        );
    }

    #[test]
    fn clamped_delta_teleports_off_primary_monitor_and_stays_inside_virtual_display() {
        // Corner-placed virtual display at (2560, 1440), size 1600x2560
        let vdd = (2560, 1440, 1600, 2560);

        // Cursor stranded on primary monitor (500, 500) -> warps to center (3360, 2720) + delta
        assert_eq!(
            apply_clamped_delta_in_monitor(Some((500, 500)), 12.4, -7.6, vdd),
            (3360 + 12, 2720 - 8)
        );
        // Unknown cursor pos -> also starts from center
        assert_eq!(
            apply_clamped_delta_in_monitor(None, 0.0, 0.0, vdd),
            (3360, 2720)
        );
        // Cursor already inside virtual display -> applies relative delta and clamps to edges
        assert_eq!(
            apply_clamped_delta_in_monitor(Some((2570, 1450)), -50.0, -50.0, vdd),
            (2560, 1440)
        );
        assert_eq!(
            apply_clamped_delta_in_monitor(Some((4150, 3990)), 100.0, 100.0, vdd),
            (2560 + 1600 - 1, 1440 + 2560 - 1)
        );
        // Non-finite delta does not corrupt cursor position
        assert_eq!(
            apply_clamped_delta_in_monitor(Some((3000, 2000)), f32::NAN, f32::INFINITY, vdd),
            (3000, 2000)
        );
    }

    #[test]
    fn maps_screen_pixels_to_virtual_desktop_without_single_pixel_stalling() {
        let vdesk = (0, 0, 3840, 2160);
        let (x0, y0) = map_screen_px_to_virtual_desktop(0, 0, vdesk);
        let (x1, y1) = map_screen_px_to_virtual_desktop(1, 1, vdesk);
        assert_eq!((x0 as u64 * 3840) / 65536, 0);
        assert_eq!((y0 as u64 * 2160) / 65536, 0);
        assert_eq!((x1 as u64 * 3840) / 65536, 1);
        assert_eq!((y1 as u64 * 2160) / 65536, 1);

        let (xm, ym) = map_screen_px_to_virtual_desktop(3839, 2159, vdesk);
        assert_eq!((xm as u64 * 3840) / 65536, 3839);
        assert_eq!((ym as u64 * 2160) / 65536, 2159);
    }

    #[test]
    fn classifies_unlock_chars_between_hardware_vk_and_unicode_fallback() {
        for ch in ['a', 'Z', '0', '9', '!', '@', '#', ' ', '~', '-', '_'] {
            assert!(
                classify_unlock_char_vk(ch),
                "expected printable ASCII '{ch}' to use hardware VK"
            );
        }
        for ch in ['你', 'é', '🚀', '\n', '\r', '\t', '\0'] {
            assert!(
                !classify_unlock_char_vk(ch),
                "expected '{ch:?}' to NOT use hardware VK"
            );
        }
    }

    #[test]
    fn keyboard_state_tracker_preserves_explicit_modifier_holds_and_releases_chords_cleanly() {
        use crate::keymap::{mac_modifiers, vk};

        let mut tracker = KeyboardStateTracker::new();

        // 1. Hardware keyboard holds Shift (mac_keycode 56), taps Right (124) twice, releases Shift.
        assert_eq!(
            tracker.process_key(56, mac_modifiers::SHIFT, true),
            vec![KeyAction {
                vk: vk::LSHIFT,
                key_up: false,
                is_extended: false
            }]
        );
        assert_eq!(
            tracker.process_key(124, mac_modifiers::SHIFT, true),
            vec![KeyAction {
                vk: vk::RIGHT,
                key_up: false,
                is_extended: true
            }]
        );
        assert_eq!(
            tracker.process_key(124, mac_modifiers::SHIFT, false),
            vec![KeyAction {
                vk: vk::RIGHT,
                key_up: true,
                is_extended: true
            }]
        );
        assert_eq!(
            tracker.process_key(56, 0, false),
            vec![KeyAction {
                vk: vk::LSHIFT,
                key_up: true,
                is_extended: false
            }]
        );

        // 2. Soft shortcut button sends Cmd+Q (mac_keycode 12 -> Alt+F4) and releases key even
        //    if modifiers already cleared before key-up.
        assert_eq!(
            tracker.process_key(12, mac_modifiers::COMMAND, true),
            vec![
                KeyAction {
                    vk: vk::LMENU,
                    key_up: false,
                    is_extended: false
                },
                KeyAction {
                    vk: vk::F4,
                    key_up: false,
                    is_extended: false
                },
            ]
        );
        assert_eq!(
            tracker.process_key(12, 0, false),
            vec![
                KeyAction {
                    vk: vk::F4,
                    key_up: true,
                    is_extended: false
                },
                KeyAction {
                    vk: vk::LMENU,
                    key_up: true,
                    is_extended: false
                },
            ]
        );

        // 3. Disconnect releases every held key and modifier cleanly.
        let _ = tracker.process_key(8, mac_modifiers::COMMAND, true);
        let released = tracker.release_all();
        assert!(released.contains(&KeyAction {
            vk: b'C' as u16,
            key_up: true,
            is_extended: false
        }));
        assert!(released.contains(&KeyAction {
            vk: vk::LCONTROL,
            key_up: true,
            is_extended: false
        }));
        assert!(tracker.release_all().is_empty());
    }

    #[test]
    fn win32_input_worker_spawns_and_joins_cleanly() {
        let worker = Win32InputWorker::spawn();
        worker.release_all_keys();
        drop(worker);
    }

    #[test]
    fn virtual_cursor_accumulates_subpixel_deltas_and_ignores_stale_readback_during_grace() {
        let bounds = (0, 0, 1920, 1080);
        let t0 = Instant::now();
        let mut vc = VirtualCursorState::new();

        // Start from known live cursor at (100, 200).
        let (pt1, send1) = vc.apply_delta(Some((100, 200)), 0.3, 0.0, bounds, t0);
        assert_eq!(pt1, (100, 200));
        assert!(
            !send1,
            "sub-0.5px move stays on pixel 100 without redundant SendInput"
        );

        // Second sub-pixel step crosses 100.5 -> sends 101 even while GetCursorPos still lags at 100!
        let (pt2, send2) = vc.apply_delta(
            Some((100, 200)),
            0.3,
            0.0,
            bounds,
            t0 + Duration::from_millis(8),
        );
        assert_eq!(pt2, (101, 200));
        assert!(send2);

        // 8 more 0.3px steps (total 10 * 0.3 = 3.0px) must land at exactly 103 with zero loss.
        let mut last_pt = pt2;
        for i in 2..10u64 {
            let (pt, _) = vc.apply_delta(
                Some((100, 200)),
                0.3,
                0.0,
                bounds,
                t0 + Duration::from_millis(8 * i),
            );
            last_pt = pt;
        }
        assert_eq!(last_pt, (103, 200));

        // After SYNTHETIC_CURSOR_GRACE expires, genuine external physical mouse movement wins.
        let (pt_ext, send_ext) = vc.apply_delta(
            Some((800, 500)),
            2.0,
            -3.0,
            bounds,
            t0 + Duration::from_millis(200),
        );
        assert_eq!(pt_ext, (802, 497));
        assert!(send_ext);
    }

    #[test]
    fn virtual_cursor_resyncs_on_absolute_move_bounds_change_and_reset() {
        let primary = (0, 0, 1920, 1080);
        let secondary = (1920, 0, 2560, 1440);
        let t0 = Instant::now();
        let mut vc = VirtualCursorState::new();

        // Absolute move primes cache cleanly inside primary monitor.
        let abs_px = vc.sync_absolute(400.0, 300.0, primary, t0);
        assert_eq!(abs_px, (400, 300));
        let (moved, send) = vc.apply_delta(
            Some((100, 100)),
            10.4,
            -5.4,
            primary,
            t0 + Duration::from_millis(5),
        );
        assert_eq!(moved, (410, 295));
        assert!(send);

        // Switching monitor bounds immediately invalidates stale primary cache and adopts new monitor live pos.
        let (switched, _) = vc.apply_delta(
            Some((2100, 700)),
            5.0,
            5.0,
            secondary,
            t0 + Duration::from_millis(10),
        );
        assert_eq!(switched, (2105, 705));

        // Explicit reset drops cached coordinates so next delta reads live_pos even inside 60ms.
        vc.reset();
        assert!(vc.cached_pos().is_none());
        let (after_reset, _) = vc.apply_delta(
            Some((2300, 800)),
            1.0,
            2.0,
            secondary,
            t0 + Duration::from_millis(12),
        );
        assert_eq!(after_reset, (2301, 802));
    }

    #[test]
    fn win32_input_worker_fires_pointer_move_callback_with_fast_input_seq() {
        let (tx, rx) = mpsc::channel();
        let worker = Win32InputWorker::spawn();
        worker.set_pointer_move_callback(Some(Arc::new(move |pt, seq| {
            let _ = tx.send((pt, seq));
        })));
        let pkt = FastInputPacket {
            op: FastInputOp::PointerMove as u8,
            flags: 0,
            aux: 42,
            f0: 0.5,
            f1: 0.25,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        worker.send_fast_input(pkt, (0, 0, 1920, 1080));
        let (pt, seq) = rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("pointer move callback");
        assert_eq!(seq, 42);
        #[cfg(not(windows))]
        assert!(pt.is_some());
        let _ = pt;
        worker.reset_virtual_cursor();
        drop(worker);
    }

    #[test]
    fn winlogon_unlock_aborts_immediately_on_desktop_leave_or_cancel_with_zero_default_leak() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        // 1. Desktop transitions Winlogon -> Default during wake sleep: ZERO Ctrl+A, Backspace,
        //    password characters, or Enter may ever be emitted onto Default desktop!
        let on_winlogon = Arc::new(AtomicBool::new(true));
        let cancel = Arc::new(AtomicBool::new(false));
        let mut emitted = Vec::new();
        let on_wl_cb = Arc::clone(&on_winlogon);
        let completed = run_winlogon_unlock_sequence(
            "SuperSecret123!",
            true,
            true,
            &cancel,
            Duration::from_millis(40),
            Duration::from_millis(5),
            Duration::from_millis(5),
            Duration::from_millis(5),
            Duration::from_millis(5),
            || on_wl_cb.load(Ordering::SeqCst),
            |c| c as i16,
            |op| {
                if matches!(op, UnlockInjectionOp::TapSpace) {
                    // Simulate user unlocking locally during wake curtain sleep -> desktop becomes Default.
                    on_winlogon.store(false, Ordering::SeqCst);
                }
                emitted.push(op);
            },
        );
        assert!(!completed);
        assert!(
            !emitted.iter().any(|op| matches!(
                op,
                UnlockInjectionOp::CtrlDown
                    | UnlockInjectionOp::TapA
                    | UnlockInjectionOp::TapBackspace
                    | UnlockInjectionOp::TypeChar { .. }
                    | UnlockInjectionOp::TapReturn
            )),
            "must emit ZERO Ctrl+A/Backspace/password/Return after leaving Winlogon: {emitted:?}"
        );

        // 2. Mid-password cancellation (e.g. session disconnect or lock->unlock): stops after first char,
        //    emitting zero remaining password chars and zero Enter.
        let cancel2 = Arc::new(AtomicBool::new(false));
        let cancel2_ref = Arc::clone(&cancel2);
        let mut emitted2 = Vec::new();
        let completed2 = run_winlogon_unlock_sequence(
            "Abcd1234",
            false,
            true,
            &cancel2,
            Duration::from_millis(5),
            Duration::from_millis(1),
            Duration::from_millis(1),
            Duration::from_millis(1),
            Duration::from_millis(1),
            || true,
            |c| c as i16,
            |op| {
                if matches!(op, UnlockInjectionOp::TypeChar { ch: 'A', .. }) {
                    cancel2_ref.store(true, Ordering::SeqCst);
                }
                emitted2.push(op);
            },
        );
        assert!(!completed2);
        let typed_chars: Vec<char> = emitted2
            .iter()
            .filter_map(|op| match op {
                UnlockInjectionOp::TypeChar { ch, .. } => Some(*ch),
                _ => None,
            })
            .collect();
        assert_eq!(typed_chars, vec!['A']);
        assert!(!emitted2.contains(&UnlockInjectionOp::TapReturn));
    }

    #[test]
    fn winlogon_unlock_readiness_skips_curtain_when_ready_and_exits_early_preserving_safety() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        // 0. Guard timing constants against accidental regression back to 955ms+ fixed sleeps.
        let worst_case_fixed_ms = WINLOGON_WAKE_MAX_SLEEP.as_millis()
            + WINLOGON_CLEAR_STEP_SLEEP.as_millis() * 3
            + WINLOGON_POST_CLEAR_SLEEP.as_millis()
            + WINLOGON_PRE_ENTER_SLEEP.as_millis();
        assert!(
            worst_case_fixed_ms <= 500,
            "worst-case fixed unlock overhead must stay <= 500ms (was 955ms), got {worst_case_fixed_ms}ms"
        );
        assert!(
            WINLOGON_CHAR_SLEEP <= Duration::from_millis(12),
            "per-char unlock delay must stay <= 12ms (was 22ms), got {:?}",
            WINLOGON_CHAR_SLEEP
        );

        // 1. Credential UI already ready (caret present): skips TriggerSas + TapSpace + wake wait!
        let cancel = Arc::new(AtomicBool::new(false));
        let mut emitted = Vec::new();
        let t0 = Instant::now();
        let ok = run_winlogon_unlock_sequence_with_readiness(
            "1234",
            true,
            true,
            &cancel,
            Duration::from_millis(80),
            Duration::from_millis(500),
            Duration::from_millis(2),
            Duration::from_millis(2),
            Duration::from_millis(2),
            Duration::from_millis(2),
            || true,
            || true,
            |c| c as i16,
            |op| emitted.push(op),
        );
        assert!(ok);
        assert!(
            t0.elapsed() < Duration::from_millis(120),
            "already-ready unlock must not wait 500ms wake sleep (took {:?})",
            t0.elapsed()
        );
        assert!(
            !emitted.contains(&UnlockInjectionOp::TriggerSas)
                && !emitted.contains(&UnlockInjectionOp::TapSpace),
            "must skip TriggerSas & TapSpace when credential UI is already ready: {emitted:?}"
        );
        assert!(emitted.contains(&UnlockInjectionOp::CtrlDown));
        assert!(emitted.contains(&UnlockInjectionOp::TapBackspace));
        assert!(emitted.contains(&UnlockInjectionOp::TapReturn));

        // 2. Curtain initially up, becomes ready shortly after min_settle -> exits early!
        let ready = Arc::new(AtomicBool::new(false));
        let ready_poll = Arc::clone(&ready);
        let ready_trigger = Arc::clone(&ready);
        let mut emitted2 = Vec::new();
        let t1 = Instant::now();
        let ok2 = run_winlogon_unlock_sequence_with_readiness(
            "ab",
            true,
            true,
            &cancel,
            Duration::from_millis(30),
            Duration::from_millis(500),
            Duration::from_millis(2),
            Duration::from_millis(2),
            Duration::from_millis(2),
            Duration::from_millis(2),
            || true,
            move || ready_poll.load(Ordering::Acquire),
            |c| c as i16,
            |op| {
                if matches!(op, UnlockInjectionOp::TapSpace) {
                    ready_trigger.store(true, Ordering::Release);
                }
                emitted2.push(op);
            },
        );
        assert!(ok2);
        assert!(emitted2.contains(&UnlockInjectionOp::TriggerSas));
        assert!(emitted2.contains(&UnlockInjectionOp::TapSpace));
        assert!(
            t1.elapsed() < Duration::from_millis(200),
            "wake readiness poll must exit early well before 500ms max (took {:?})",
            t1.elapsed()
        );

        // 3. Desktop leaves Winlogon during wake readiness poll -> immediate abort, ZERO Default leak!
        let on_winlogon = Arc::new(AtomicBool::new(true));
        let on_wl_check = Arc::clone(&on_winlogon);
        let on_wl_flip = Arc::clone(&on_winlogon);
        let mut emitted3 = Vec::new();
        let ok3 = run_winlogon_unlock_sequence_with_readiness(
            "Secret!",
            true,
            true,
            &cancel,
            Duration::from_millis(20),
            Duration::from_millis(300),
            Duration::from_millis(2),
            Duration::from_millis(2),
            Duration::from_millis(2),
            Duration::from_millis(2),
            move || on_wl_check.load(Ordering::SeqCst),
            move || {
                on_wl_flip.store(false, Ordering::SeqCst);
                true
            },
            |c| c as i16,
            |op| emitted3.push(op),
        );
        assert!(!ok3);
        assert!(
            !emitted3.iter().any(|op| matches!(
                op,
                UnlockInjectionOp::CtrlDown
                    | UnlockInjectionOp::TapA
                    | UnlockInjectionOp::TapBackspace
                    | UnlockInjectionOp::TypeChar { .. }
                    | UnlockInjectionOp::TapReturn
            )),
            "must emit ZERO credentials after leaving Winlogon during readiness poll: {emitted3:?}"
        );
    }

    #[test]
    fn vk_key_scan_ex_decodes_non_us_layouts_and_unicode_fallback() {
        // German QWERTZ layout:
        // - 'z' sits on VK_Y (0x59) without shift
        // - '@' requires AltGr+Q (Ctrl=0x02 | Alt=0x04 -> 0x0600 | b'Q')
        // - '!' requires Shift+1 (0x0100 | b'1')
        // - 'ß' / unmapped returns -1 -> falls back cleanly to UTF-16 Unicode injection
        let german_qwertz = |ch_u16: u16| -> i16 {
            match char::from_u32(u32::from(ch_u16)) {
                Some('z') => 0x0059_u16 as i16,
                Some('@') => (0x0600_u16 | u16::from(b'Q')) as i16,
                Some('!') => (0x0100_u16 | u16::from(b'1')) as i16,
                _ => -1,
            }
        };

        assert_eq!(
            plan_unlock_char_injection('z', german_qwertz),
            UnlockCharPlan::HardwareVk(VkScanStroke {
                vk: 0x59,
                shift: false,
                ctrl: false,
                alt: false,
            })
        );
        assert_eq!(
            plan_unlock_char_injection('@', german_qwertz),
            UnlockCharPlan::HardwareVk(VkScanStroke {
                vk: u16::from(b'Q'),
                shift: false,
                ctrl: true,
                alt: true,
            })
        );
        assert_eq!(
            plan_unlock_char_injection('!', german_qwertz),
            UnlockCharPlan::HardwareVk(VkScanStroke {
                vk: u16::from(b'1'),
                shift: true,
                ctrl: false,
                alt: false,
            })
        );
        // Unmapped ASCII falls back to Unicode UTF-16
        assert_eq!(
            plan_unlock_char_injection('~', german_qwertz),
            UnlockCharPlan::UnicodeUtf16(vec![b'~' as u16])
        );
        // Non-ASCII character uses Unicode UTF-16 directly
        assert_eq!(
            plan_unlock_char_injection('ß', german_qwertz),
            UnlockCharPlan::UnicodeUtf16(vec!['ß' as u16])
        );
        // Invalid/Hankaku shift bits (> 0x07) fall back to Unicode instead of sending broken VK
        assert_eq!(decode_vk_key_scan_result(0x0841_u16 as i16), None);
        assert_eq!(decode_vk_key_scan_result(-1), None);
    }

    #[test]
    fn multiline_text_commit_in_terminal_routes_to_transient_clipboard_paste_with_seq_guarded_restore()
     {
        use crate::windows_mgr::interaction::active_app_from_exe_path;

        let wt = active_app_from_exe_path(r"C:\Program Files\WindowsApps\wt.exe").unwrap();
        let vscode =
            active_app_from_exe_path(r"C:\Program Files\Microsoft VS Code\Code.exe").unwrap();
        let notepad = active_app_from_exe_path(r"C:\Windows\System32\notepad.exe").unwrap();
        assert!(wt.is_terminal);
        assert!(vscode.is_terminal);
        assert!(!notepad.is_terminal);

        // Multiline command in terminal/IDE with bracketed_paste_if_multiline=true MUST route to
        // TransientClipboardPaste (with normalized '\n') instead of raw '\n' KEYEVENTF_UNICODE.
        assert_eq!(
            plan_text_commit(
                "rm -rf a\r\necho b\rc",
                true,
                Some(r"C:\Program Files\WindowsApps\wt.exe")
            ),
            TextCommitPlan::TransientClipboardPaste {
                text: "rm -rf a\necho b\nc".to_string(),
                shortcut: TerminalPasteShortcut::CtrlShiftV,
            }
        );
        assert_eq!(
            plan_text_commit(
                "line1\nline2",
                true,
                Some(r"C:\Program Files\Microsoft VS Code\Code.exe")
            ),
            TextCommitPlan::TransientClipboardPaste {
                text: "line1\nline2".to_string(),
                shortcut: TerminalPasteShortcut::ShiftInsert,
            }
        );

        // Single-line text in terminal, multiline with bracketed_paste=false, or non-terminal app
        // keeps direct KEYEVENTF_UNICODE injection.
        assert!(matches!(
            plan_text_commit("echo hello", true, Some("wt.exe")),
            TextCommitPlan::UnicodeSendInput { .. }
        ));
        assert!(matches!(
            plan_text_commit("line1\nline2", false, Some("wt.exe")),
            TextCommitPlan::UnicodeSendInput { .. }
        ));
        assert!(matches!(
            plan_text_commit("line1\nline2", true, Some("notepad.exe")),
            TextCommitPlan::UnicodeSendInput { .. }
        ));

        // Sequence-number-guarded restore: restores prior clipboard when sequence matches.
        let events = std::cell::RefCell::new(Vec::new());
        let ok = run_transient_clipboard_paste_sequence(
            "echo 1\necho 2",
            || Some("prior-user-clip".to_string()),
            |txt| {
                events.borrow_mut().push(format!("write:{txt}"));
                Ok(42u32)
            },
            || events.borrow_mut().push("paste-chord".to_string()),
            || events.borrow_mut().push("wait".to_string()),
            || 42u32,
            |saved| events.borrow_mut().push(format!("restore:{saved}")),
        );
        assert!(ok);
        assert_eq!(
            events.into_inner(),
            vec![
                "write:echo 1\necho 2",
                "paste-chord",
                "wait",
                "restore:prior-user-clip"
            ]
        );

        // Sequence-number mismatch (user/app copied something else during paste wait): MUST NOT
        // clobber the newer clipboard content.
        let mut restored_on_mismatch = false;
        let ok2 = run_transient_clipboard_paste_sequence(
            "echo 1\necho 2",
            || Some("old-clip".to_string()),
            |_| Ok(42u32),
            || {},
            || {},
            || 43u32,
            |_| restored_on_mismatch = true,
        );
        assert!(ok2);
        assert!(
            !restored_on_mismatch,
            "clipboard restore must be skipped when GetClipboardSequenceNumber() changed"
        );
    }

    #[test]
    fn held_pointer_state_tracker_releases_mouse_buttons_and_synthetic_pen_contact_range() {
        let mut tracker = HeldPointerStateTracker::new();

        // Hold Left + Right mouse buttons AND active synthetic PT_PEN contact.
        tracker.on_mouse_button(MouseButton::Left, true);
        tracker.on_mouse_button(MouseButton::Right, true);
        tracker.on_mouse_button(MouseButton::Middle, true);
        tracker.on_mouse_button(MouseButton::Middle, false);
        tracker.on_stylus_state(640, 480, true, true, false);
        assert!(tracker.is_pen_active());

        let actions = tracker.release_all();
        assert_eq!(
            actions,
            vec![
                PointerReleaseAction::MouseButtonUp(MouseButton::Left),
                PointerReleaseAction::MouseButtonUp(MouseButton::Right),
                PointerReleaseAction::SyntheticPenUp {
                    screen_x: 640,
                    screen_y: 480,
                    was_in_contact: true,
                    was_in_range: true,
                },
            ]
        );
        assert!(!tracker.is_pen_active());
        assert!(tracker.release_all().is_empty());

        // Hover-only pen state releases cleanly with was_in_contact=false, was_in_range=true.
        tracker.on_stylus_state(120, 240, false, true, false);
        assert_eq!(
            tracker.release_all(),
            vec![PointerReleaseAction::SyntheticPenUp {
                screen_x: 120,
                screen_y: 240,
                was_in_contact: false,
                was_in_range: true,
            }]
        );

        // Mouse-fallback pen contact emits FallbackPenMouseLeftUp when Left button wasn't already held.
        tracker.on_stylus_state(300, 300, true, true, true);
        assert_eq!(
            tracker.release_all(),
            vec![PointerReleaseAction::FallbackPenMouseLeftUp]
        );
    }

    #[test]
    fn terminal_process_name_classifier_handles_bare_and_full_paths() {
        for exe in [
            "WindowsTerminal.exe",
            "C:\\Program Files\\WindowsApps\\Microsoft.WindowsTerminal\\wt.exe",
            "C:\\Windows\\System32\\conhost.exe",
            "CMD.EXE",
            "powershell.exe",
            "pwsh.exe",
            "C:/Program Files/Git/usr/bin/mintty.exe",
            "alacritty.exe",
            "wezterm-gui.exe",
            "kitty.exe",
            "Code.exe",
            "C:\\Users\\dev\\AppData\\Local\\Programs\\Microsoft VS Code\\Code.exe",
            "cursor.exe",
            "idea64.exe",
        ] {
            assert!(
                is_terminal_process_name(exe),
                "expected '{exe}' to classify as terminal/IDE"
            );
        }

        for non_term in [
            "",
            "   ",
            "notepad.exe",
            "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
            "WINWORD.EXE",
            "explorer.exe",
            "WeChat.exe",
        ] {
            assert!(
                !is_terminal_process_name(non_term),
                "expected '{non_term}' to NOT classify as terminal/IDE"
            );
        }
    }

    #[test]
    fn normalize_newlines_converts_crlf_and_cr_without_appending_enter() {
        assert_eq!(
            normalize_newlines("git status\r\necho hi\rls -la"),
            "git status\necho hi\nls -la"
        );
        assert_eq!(normalize_newlines("你好世界"), "你好世界");
        assert!(!normalize_newlines("echo 1").ends_with('\n'));
        assert!(!normalize_newlines("echo 1").ends_with('\r'));
    }

    #[test]
    fn plan_text_commit_routes_terminal_multiline_safely_and_keeps_editors_unicode() {
        assert_eq!(
            plan_text_commit("", true, Some("WindowsTerminal.exe")),
            TextCommitPlan::Empty
        );

        // Modern Windows Terminal multiline -> TransientClipboardPaste with Ctrl+Shift+V
        let wt_plan = plan_text_commit(
            "git status\r\ngit diff\rls",
            true,
            Some("C:\\Program Files\\WindowsApps\\WindowsTerminal.exe"),
        );
        assert_eq!(
            wt_plan,
            TextCommitPlan::TransientClipboardPaste {
                text: "git status\ngit diff\nls".into(),
                shortcut: TerminalPasteShortcut::CtrlShiftV,
            }
        );
        if let TextCommitPlan::TransientClipboardPaste { text, shortcut } = wt_plan {
            assert!(!text.contains("\x1b[200~"));
            assert!(!text.contains("\x1b[201~"));
            assert!(!text.ends_with('\n'));
            assert_eq!(
                shortcut.paste_chord(),
                TranslatedKeyChord {
                    modifiers: vec![vk::LCONTROL, vk::LSHIFT],
                    key: b'V' as u16,
                    is_extended: false,
                }
            );
        }

        // Classic console / mintty / VS Code multiline -> Shift+Insert (avoids VS Code Ctrl+Shift+V conflict)
        for proc_name in [
            "conhost.exe",
            "cmd.exe",
            "pwsh.exe",
            "mintty.exe",
            "Code.exe",
        ] {
            let plan = plan_text_commit("line1\r\nline2", true, Some(proc_name));
            assert_eq!(
                plan,
                TextCommitPlan::TransientClipboardPaste {
                    text: "line1\nline2".into(),
                    shortcut: TerminalPasteShortcut::ShiftInsert,
                },
                "expected ShiftInsert clipboard paste for {proc_name}"
            );
        }
        assert_eq!(
            TerminalPasteShortcut::ShiftInsert.paste_chord(),
            TranslatedKeyChord {
                modifiers: vec![vk::LSHIFT],
                key: VK_INSERT,
                is_extended: true,
            }
        );

        // Single-line terminal commit stays on direct UTF-16 KEYEVENTF_UNICODE (zero clipboard touch)
        assert_eq!(
            plan_text_commit("ls -la", true, Some("WindowsTerminal.exe")),
            TextCommitPlan::UnicodeSendInput {
                text: "ls -la".into(),
            }
        );

        // Multiline with bracketed_paste_if_multiline=false stays on UnicodeSendInput
        assert_eq!(
            plan_text_commit("echo 1\necho 2", false, Some("WindowsTerminal.exe")),
            TextCommitPlan::UnicodeSendInput {
                text: "echo 1\necho 2".into(),
            }
        );

        // Ordinary non-terminal editor multiline stays on clean UnicodeSendInput with ZERO \x1b[200~ leakage
        let notepad_plan = plan_text_commit("第一行\r\n第二行", true, Some("notepad.exe"));
        assert_eq!(
            notepad_plan,
            TextCommitPlan::UnicodeSendInput {
                text: "第一行\n第二行".into(),
            }
        );
        if let TextCommitPlan::UnicodeSendInput { text } = notepad_plan {
            assert!(!text.contains("\x1b[200~"));
            assert!(!text.contains("\x1b[201~"));
        }

        // Unknown foreground process falls back safely to UnicodeSendInput
        assert_eq!(
            plan_text_commit("a\nb", true, None),
            TextCommitPlan::UnicodeSendInput {
                text: "a\nb".into(),
            }
        );

        // Clipboard sequence restore guard
        assert!(should_restore_clipboard_seq(99, 99));
        assert!(!should_restore_clipboard_seq(100, 99));
    }

    #[test]
    fn gamepad_fast_input_packets_are_never_coalesced_with_pointer_moves() {
        let gp_pkt = vela_protocol::GamepadState {
            slot: 0,
            buttons: vela_protocol::GAMEPAD_BTN_SOUTH,
            lx: 0.25,
            ly: 0.75,
            rx: 0.0,
            ry: 0.0,
            lt: 100,
            rt: 200,
        }
        .to_fast_packet(false);
        assert!(!is_coalescible_fast_packet(&gp_pkt));

        let move_pkt = FastInputPacket {
            op: FastInputOp::PointerMove as u8,
            flags: 0,
            aux: 0,
            f0: 0.5,
            f1: 0.5,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        assert!(is_coalescible_fast_packet(&move_pkt));
    }

    #[test]
    fn bounded_input_queue_conserves_deltas_and_scrolls_and_preserves_edges() {
        let mut q = BoundedInputQueue::new(32);
        let bounds = (0, 0, 1920, 1080);

        // 1. Absolute PointerMove coalesces to latest value & newest aux echo seq.
        for i in 1..=200u16 {
            assert!(q.push(InputWorkerCmd::FastInput {
                pkt: FastInputPacket {
                    op: FastInputOp::PointerMove as u8,
                    flags: 0,
                    aux: i,
                    f0: f32::from(i) / 200.0,
                    f1: 0.5,
                    f2: 0.0,
                    f3: 0.0,
                    f4: 0.0,
                },
                monitor_bounds: bounds,
                geometry: None,
                desktop_epoch: Some(1),
                desktop_policy: crate::lock_screen::DesktopSwitchPolicy::DefaultOnly,
            }));
        }
        assert_eq!(q.stats.depth, 1);
        assert_eq!(q.stats.coalesced_pointer_moves, 199);
        match q.pop().unwrap() {
            InputWorkerCmd::FastInput { pkt, .. } => {
                assert_eq!(pkt.aux, 200);
                assert!((pkt.f0 - 1.0).abs() < 1e-6);
            }
            _ => panic!("expected coalesced PointerMove"),
        }

        // 2. Relative PointerDelta accumulates losslessly in f64 across 1000 subpixel samples.
        for i in 1..=1000u16 {
            assert!(q.push(InputWorkerCmd::FastInput {
                pkt: FastInputPacket {
                    op: FastInputOp::PointerDelta as u8,
                    flags: 0,
                    aux: i,
                    f0: 0.25,
                    f1: -0.5,
                    f2: 0.0,
                    f3: 0.0,
                    f4: 0.0,
                },
                monitor_bounds: bounds,
                geometry: None,
                desktop_epoch: Some(1),
                desktop_policy: crate::lock_screen::DesktopSwitchPolicy::DefaultOnly,
            }));
        }
        assert_eq!(q.stats.depth, 1);
        assert_eq!(q.stats.coalesced_pointer_deltas, 999);
        assert_eq!(q.stats.dropped_overflow, 0);
        match q.pop().unwrap() {
            InputWorkerCmd::CoalescedDelta {
                dx,
                dy,
                aux,
                is_fast,
                ..
            } => {
                assert!(is_fast);
                assert_eq!(aux, 1000);
                assert!((dx - 250.0).abs() < 1e-9);
                assert!((dy - -500.0).abs() < 1e-9);
            }
            _ => panic!("expected CoalescedDelta"),
        }

        // 3. Scroll accumulates losslessly in f64 and NEVER merges across a button edge barrier.
        assert!(q.push(InputWorkerCmd::FastInput {
            pkt: FastInputPacket {
                op: FastInputOp::Scroll as u8,
                flags: 0,
                aux: 1,
                f0: 0.2,
                f1: 0.3,
                f2: 1.5,
                f3: -2.0,
                f4: 0.0,
            },
            monitor_bounds: bounds,
            geometry: None,
            desktop_epoch: Some(1),
            desktop_policy: crate::lock_screen::DesktopSwitchPolicy::DefaultOnly,
        }));
        assert!(q.push(InputWorkerCmd::FastInput {
            pkt: FastInputPacket {
                op: FastInputOp::Scroll as u8,
                flags: 0,
                aux: 2,
                f0: 0.4,
                f1: 0.5,
                f2: 2.5,
                f3: -3.0,
                f4: 0.0,
            },
            monitor_bounds: bounds,
            geometry: None,
            desktop_epoch: Some(1),
            desktop_policy: crate::lock_screen::DesktopSwitchPolicy::DefaultOnly,
        }));
        assert!(q.push(InputWorkerCmd::Input {
            event: InputEvent::PointerButton {
                x_norm: 0.4,
                y_norm: 0.5,
                button: MouseButton::Left,
                down: true,
                use_current_pos: true,
            },
            monitor_bounds: bounds,
            geometry: None,
            desktop_epoch: Some(1),
            desktop_policy: crate::lock_screen::DesktopSwitchPolicy::DefaultOnly,
        }));
        assert!(q.push(InputWorkerCmd::FastInput {
            pkt: FastInputPacket {
                op: FastInputOp::Scroll as u8,
                flags: 0,
                aux: 3,
                f0: 0.6,
                f1: 0.7,
                f2: 10.0,
                f3: 20.0,
                f4: 0.0,
            },
            monitor_bounds: bounds,
            geometry: None,
            desktop_epoch: Some(1),
            desktop_policy: crate::lock_screen::DesktopSwitchPolicy::DefaultOnly,
        }));
        assert_eq!(q.stats.depth, 3);
        match q.pop().unwrap() {
            InputWorkerCmd::CoalescedScroll {
                x_norm,
                y_norm,
                dx,
                dy,
                ..
            } => {
                assert!((x_norm - 0.4).abs() < 1e-6);
                assert!((y_norm - 0.5).abs() < 1e-6);
                assert!((dx - 4.0).abs() < 1e-9);
                assert!((dy - -5.0).abs() < 1e-9);
            }
            _ => panic!("expected first CoalescedScroll before button barrier"),
        }
        assert!(matches!(
            q.pop().unwrap(),
            InputWorkerCmd::Input {
                event: InputEvent::PointerButton { down: true, .. },
                ..
            }
        ));
        match q.pop().unwrap() {
            InputWorkerCmd::CoalescedScroll { dx, dy, .. } => {
                assert!((dx - 10.0).abs() < 1e-9);
                assert!((dy - 20.0).abs() < 1e-9);
            }
            _ => panic!("expected second CoalescedScroll after button barrier"),
        }

        // 4. Hard bound prioritizes ReleaseAllKeys and reports overflow observably.
        for i in 0..40 {
            let _ = q.push(InputWorkerCmd::ClipboardText(format!("clip-{i}")));
        }
        assert!(q.stats.dropped_overflow > 0);
        assert!(q.push(InputWorkerCmd::ReleaseAllKeys));
        assert!(
            q.items
                .iter()
                .any(|c| matches!(c, InputWorkerCmd::ReleaseAllKeys))
        );
    }

    #[test]
    fn relative_game_mode_emits_pure_relative_move_with_f64_remainder_and_zero_center_warp_runaway()
    {
        // Corner 200% VDD monitor (3840, 2160, 2600, 1200) matching SURFIRE-SERVER GTA forensics.
        let vdd_bounds = (3840, 2160, 2600, 1200);
        let center = (3840 + 1300, 2160 + 600);
        let t0 = Instant::now();
        let mut vc = VirtualCursorState::new();
        let mut acc = RelativeMouseAccumulator::new();

        // Prime desktop virtual cursor first, then enter 3D game where game calls SetCursorPos(center)
        // every frame AND hides/clips cursor.
        vc.sync_absolute(f64::from(center.0), f64::from(center.1), vdd_bounds, t0);

        // 100 consecutive sub-pixel pans of (+1.35, -0.65) while game warps live_pos back to center!
        let mut total_dx: i32 = 0;
        let mut total_dy: i32 = 0;
        for step in 0..100u64 {
            let (planned, target_px, mode) = plan_pointer_delta_dispatch(
                1.35,
                -0.65,
                false,
                true, // OS cursor hidden (CURSOR_SHOWING == 0)
                false,
                Some(center), // game keeps warping cursor back to center every 8ms!
                vdd_bounds,
                None,
                &mut vc,
                &mut acc,
                t0 + Duration::from_millis(step * 8),
            );
            assert_eq!(mode, PointerDeltaMode::RelativeGame);
            assert!(
                target_px.is_none(),
                "RelativeGame must never emit synthetic visible=true cursor echo"
            );
            assert!(
                vc.cached_pos().is_none(),
                "RelativeGame must bypass and clear VirtualCursorState"
            );
            match planned {
                PlannedMouseMove::RelativeMove { dx, dy } => {
                    // Constant bounded counts (1..=2, -1..=0) — ZERO quadratic SetCursorPos runaway!
                    assert!((1..=2).contains(&dx), "unexpected runaway dx={dx}");
                    assert!((-1..=0).contains(&dy), "unexpected runaway dy={dy}");
                    total_dx += dx;
                    total_dy += dy;
                }
                PlannedMouseMove::DesktopAbsolute { .. } => {
                    panic!("RelativeGame must NEVER emit MOUSEEVENTF_ABSOLUTE");
                }
                PlannedMouseMove::None => {}
            }
        }
        // 100 * 1.35 = 135.0, 100 * -0.65 = -65.0 — exact sub-pixel conservation!
        assert_eq!(total_dx, 135);
        assert_eq!(total_dy, -65);
        assert!(acc.remainder().0.abs() < 1e-9);
        assert!(acc.remainder().1.abs() < 1e-9);

        // Also verify cursor-confinement detector matches borderless 2134x1200 game on 2600x1200 VDD.
        let vodka_win = (3840, 2160, 3840 + 2134, 2160 + 1200);
        assert!(is_cursor_clipped_to_foreground_window(
            vodka_win, vodka_win, vdd_bounds
        ));
        assert!(is_cursor_clipped_to_foreground_window(
            (4900, 2760, 4901, 2761),
            vodka_win,
            vdd_bounds
        ));
        // Unclipped full virtual desktop (0,0)-(6440,3360) must NOT trigger relative mode.
        assert!(!is_cursor_clipped_to_foreground_window(
            (0, 0, 6440, 3360),
            (0, 0, 6440, 3360),
            vdd_bounds
        ));
        // Full single-monitor clip equal to monitor_bounds must NOT trigger relative mode.
        assert!(!is_cursor_clipped_to_foreground_window(
            (3840, 2160, 3840 + 2600, 2160 + 1200),
            (3840, 2160, 3840 + 2600, 2160 + 1200),
            vdd_bounds
        ));
    }

    #[test]
    fn desktop_2d_pointer_delta_scales_by_dpi_percent_with_f64_subpixel_remainder() {
        use crate::display::{ContentViewportPx, DisplayGeometrySnapshot, DisplayRectPx};

        let vdd_rect = DisplayRectPx::new(3840, 2160, 2600, 1200);
        let geom = DisplayGeometrySnapshot {
            epoch: 1,
            stable_device_id: "dev:vdd".into(),
            device_name: r"\\.\DISPLAY5".into(),
            display_id: "disp5".into(),
            desktop_epoch: 1,
            monitor_rect_px: vdd_rect,
            work_area_px: vdd_rect,
            virtual_desktop_rect_px: DisplayRectPx::new(0, 0, 6440, 3360),
            dpi_x: 192,
            dpi_y: 192,
            dpi_percent: 200,
            rotation: 0,
            capture_rect_px: vdd_rect,
            encoded_size: (1600, 738),
            content_viewport: ContentViewportPx::full(1600, 738),
            is_primary: false,
            is_virtual: true,
        };
        assert_eq!(desktop_delta_dpi_scale(Some(&geom)), 2.0);
        assert_eq!(desktop_delta_dpi_scale(None), 1.0);

        let t0 = Instant::now();
        let mut vc = VirtualCursorState::new();
        let mut acc = RelativeMouseAccumulator::new();
        let start = (3840 + 100, 2160 + 100);

        // Two logical steps of (+10.25, +0.25) @ 200% DPI -> (+20.5, +0.5) each = (+41, +1) physical px!
        let (mv1, px1, mode1) = plan_pointer_delta_dispatch(
            10.25,
            0.25,
            false,
            false,
            false,
            Some(start),
            vdd_rect.to_tuple(),
            Some(&geom),
            &mut vc,
            &mut acc,
            t0,
        );
        assert_eq!(mode1, PointerDeltaMode::DesktopAbsolute);
        assert_eq!(px1, Some((3840 + 121, 2160 + 101)));
        assert_eq!(
            mv1,
            PlannedMouseMove::DesktopAbsolute {
                screen_x: 3840 + 121,
                screen_y: 2160 + 101,
            }
        );

        let (mv2, px2, mode2) = plan_pointer_delta_dispatch(
            10.25,
            0.25,
            false,
            false,
            false,
            Some(start),
            vdd_rect.to_tuple(),
            Some(&geom),
            &mut vc,
            &mut acc,
            t0 + Duration::from_millis(8),
        );
        assert_eq!(mode2, PointerDeltaMode::DesktopAbsolute);
        assert_eq!(px2, Some((3840 + 141, 2160 + 101)));
        assert_eq!(
            mv2,
            PlannedMouseMove::DesktopAbsolute {
                screen_x: 3840 + 141,
                screen_y: 2160 + 101,
            }
        );

        // Explicit RAW_RELATIVE (flags & 0x01) switches to RelativeGame without DPI scaling
        // and resets VirtualCursorState cleanly.
        let (mv_rel, px_rel, mode_rel) = plan_pointer_delta_dispatch(
            10.0,
            -5.0,
            true,
            false,
            false,
            Some((3840 + 141, 2160 + 101)),
            vdd_rect.to_tuple(),
            Some(&geom),
            &mut vc,
            &mut acc,
            t0 + Duration::from_millis(16),
        );
        assert_eq!(mode_rel, PointerDeltaMode::RelativeGame);
        assert!(px_rel.is_none());
        assert_eq!(mv_rel, PlannedMouseMove::RelativeMove { dx: 10, dy: -5 });
    }

    #[test]
    fn bounded_queue_separates_raw_relative_and_desktop_coalesced_deltas() {
        let mut q = BoundedInputQueue::new(32);
        let bounds = (0, 0, 1920, 1080);
        let desktop_pkt = FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: 0,
            aux: 1,
            f0: 3.0,
            f1: 4.0,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        let raw_pkt = FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: POINTER_DELTA_FLAG_RAW_RELATIVE,
            aux: 2,
            f0: 5.0,
            f1: -2.0,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        assert!(q.push(InputWorkerCmd::FastInput {
            pkt: desktop_pkt,
            monitor_bounds: bounds,
            geometry: None,
            desktop_epoch: Some(1),
            desktop_policy: crate::lock_screen::DesktopSwitchPolicy::DefaultOnly,
        }));
        assert!(q.push(InputWorkerCmd::FastInput {
            pkt: raw_pkt,
            monitor_bounds: bounds,
            geometry: None,
            desktop_epoch: Some(1),
            desktop_policy: crate::lock_screen::DesktopSwitchPolicy::DefaultOnly,
        }));
        assert_eq!(
            q.stats.depth, 2,
            "desktop and raw-relative PointerDelta packets must never coalesce across mode boundary"
        );
    }

    #[test]
    fn desktop_attach_cache_avoids_per_input_churn_and_reattaches_on_epoch_or_invalidation() {
        let t0 = Instant::now();
        let mut cache = DesktopAttachCache::new();
        assert!(cache.should_attempt(1, t0));
        cache.record_result(1, true, t0);
        // Same epoch: zero redundant OpenInputDesktop calls across 240Hz input!
        assert!(cache.is_attached_for(1, t0 + Duration::from_millis(4)));
        assert!(!cache.should_attempt(1, t0 + Duration::from_secs(60)));
        // Desktop epoch transition (e.g. lock/UAC): re-attaches immediately!
        assert!(!cache.is_attached_for(2, t0 + Duration::from_secs(60)));
        assert!(cache.should_attempt(2, t0 + Duration::from_secs(60)));
        cache.record_result(2, true, t0 + Duration::from_secs(60));
        assert!(cache.is_attached_for(2, t0 + Duration::from_secs(61)));
        // Invalidation after SendInput==0 forces retry once retry interval elapses.
        cache.invalidate();
        assert!(!cache.is_attached_for(2, t0 + Duration::from_secs(61)));
        assert!(cache.should_attempt(2, t0 + Duration::from_secs(61)));
    }

    #[test]
    fn win32_input_worker_stamps_focus_arbitrator_and_suppresses_relative_cursor_echo() {
        let worker = Win32InputWorker::spawn();
        let arb = Arc::new(FocusArbitrator::new());
        let os_hidden = Arc::new(AtomicBool::new(false));
        let rel_flag = Arc::new(AtomicBool::new(false));
        let (ptr_tx, ptr_rx) = mpsc::channel();
        let (post_tx, post_rx) = mpsc::channel();

        worker.set_focus_arbitrator(Some(Arc::clone(&arb)));
        worker.set_os_cursor_hidden_flag(Some(Arc::clone(&os_hidden)));
        worker.set_relative_mode_flag(Some(Arc::clone(&rel_flag)));
        worker.set_pointer_move_callback(Some(Arc::new(move |pt, seq| {
            let _ = ptr_tx.send((pt, seq));
        })));
        worker.set_post_send_callback(Some(Arc::new(move || {
            let _ = post_tx.send(crate::windows_mgr::interaction::current_tick_ms());
        })));

        // Desktop delta emits Some(pt) and sets relative_mode = false.
        let desktop_pkt = FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: 0,
            aux: 10,
            f0: 6.0,
            f1: -4.0,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        worker.send_fast_input(desktop_pkt, (0, 0, 1920, 1080));
        let (pt, seq) = ptr_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("desktop echo expected");
        assert!(pt.is_some());
        assert_eq!(seq, 10);
        let stamp_ms = post_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("post-send stamp expected");
        assert!(!rel_flag.load(Ordering::Relaxed));
        assert_eq!(
            arb.check_click_at(stamp_ms, stamp_ms + 5, false),
            crate::windows_mgr::interaction::FocusDecision::Allow
        );

        // Relative delta (flags & 0x01) sets relative_mode = true, wakes cursor ONCE with None,
        // and emits ZERO subsequent cursor callbacks.
        let raw_pkt1 = FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: POINTER_DELTA_FLAG_RAW_RELATIVE,
            aux: 11,
            f0: 15.0,
            f1: -8.0,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        let raw_pkt2 = FastInputPacket {
            aux: 12,
            ..raw_pkt1
        };
        worker.send_fast_input(raw_pkt1, (0, 0, 1920, 1080));
        let (pt_hide, seq_hide) = ptr_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("single hide wakeup expected on desktop -> relative transition");
        assert!(pt_hide.is_none());
        assert_eq!(seq_hide, 11);
        let _ = post_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(rel_flag.load(Ordering::Relaxed));

        worker.send_fast_input(raw_pkt2, (0, 0, 1920, 1080));
        let _ = post_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            ptr_rx.recv_timeout(Duration::from_millis(40)).is_err(),
            "steady-state relative mode must emit zero cursor echoes"
        );
        drop(worker);
    }

    #[test]
    fn reusable_clipboard_worker_handles_chained_pastes_preserves_original_snapshot_and_joins() {
        struct MockClipboardState {
            current: String,
            seq: u32,
            events: Vec<String>,
        }
        struct MockClipboardBackend {
            state: Arc<Mutex<MockClipboardState>>,
            notify_tx: mpsc::Sender<String>,
        }
        impl ClipboardBackend for MockClipboardBackend {
            type Snapshot = String;

            fn write_text(&self, text: &str) {
                let mut st = self.state.lock().unwrap();
                st.current = text.to_string();
                st.seq = st.seq.wrapping_add(1);
                st.events.push(format!("write_text:{text}"));
                let _ = self.notify_tx.send(format!("write_text:{text}"));
            }

            fn write_image(&self, mime: &str, bytes: &[u8]) {
                let mut st = self.state.lock().unwrap();
                st.current = format!("image:{mime}:{}", bytes.len());
                st.seq = st.seq.wrapping_add(1);
                st.events.push(format!("write_image:{mime}"));
                let _ = self.notify_tx.send(format!("write_image:{mime}"));
            }

            fn current_seq(&self) -> u32 {
                self.state.lock().unwrap().seq
            }

            fn swap_transient_text(&self, text: &str) -> Option<(Self::Snapshot, u32)> {
                let mut st = self.state.lock().unwrap();
                let prev = st.current.clone();
                st.current = text.to_string();
                st.seq = st.seq.wrapping_add(1);
                let seq = st.seq;
                st.events.push(format!("swap:{text}"));
                let _ = self.notify_tx.send(format!("swap:{text}"));
                Some((prev, seq))
            }

            fn send_paste_chord(&self, shortcut: TerminalPasteShortcut) {
                let mut st = self.state.lock().unwrap();
                st.events.push(format!("chord:{shortcut:?}"));
                let _ = self.notify_tx.send(format!("chord:{shortcut:?}"));
            }

            fn restore_snapshot(&self, snapshot: &Self::Snapshot) {
                let mut st = self.state.lock().unwrap();
                st.current = snapshot.clone();
                st.seq = st.seq.wrapping_add(1);
                st.events.push(format!("restore:{snapshot}"));
                let _ = self.notify_tx.send(format!("restore:{snapshot}"));
            }
        }

        let state = Arc::new(Mutex::new(MockClipboardState {
            current: "original-user-clip".to_string(),
            seq: 10,
            events: Vec::new(),
        }));
        let (tx, rx) = mpsc::channel();
        let worker = ClipboardWorker::spawn_with_backend(
            MockClipboardBackend {
                state: Arc::clone(&state),
                notify_tx: tx,
            },
            Arc::new(AtomicU64::new(1)),
            Duration::from_millis(60),
        );

        // Chained transient pastes within the restore window MUST preserve "original-user-clip"
        // (not clobber it with "line1\nline2") and restore it once after the delay.
        worker.send_transient_paste(
            "line1\nline2".to_string(),
            TerminalPasteShortcut::CtrlShiftV,
            Some(1),
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "swap:line1\nline2"
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "chord:CtrlShiftV"
        );

        worker.send_transient_paste(
            "line3\nline4".to_string(),
            TerminalPasteShortcut::ShiftInsert,
            Some(1),
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "swap:line3\nline4"
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "chord:ShiftInsert"
        );

        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "restore:original-user-clip"
        );
        assert_eq!(state.lock().unwrap().current, "original-user-clip");

        // Explicit write_text supersedes an armed transient restore so new remote clipboard text
        // is never overwritten by a stale pre-paste snapshot.
        worker.send_transient_paste(
            "temp\npaste".to_string(),
            TerminalPasteShortcut::CtrlShiftV,
            Some(1),
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "swap:temp\npaste"
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "chord:CtrlShiftV"
        );
        worker.send_text("synced-from-phone".to_string());
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "write_text:synced-from-phone"
        );
        assert!(
            rx.recv_timeout(Duration::from_millis(120)).is_err(),
            "explicit clipboard sync must cancel armed transient paste restore"
        );
        assert_eq!(state.lock().unwrap().current, "synced-from-phone");

        // Clean shutdown restores any armed transient clipboard immediately on drop.
        worker.send_transient_paste(
            "drop\npaste".to_string(),
            TerminalPasteShortcut::ShiftInsert,
            Some(1),
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "swap:drop\npaste"
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "chord:ShiftInsert"
        );
        drop(worker);
        assert_eq!(state.lock().unwrap().current, "synced-from-phone");
    }

    #[test]
    fn capability_gated_pointer_delta_scaling_preserves_legacy_v081_and_negotiated_v083_1to1() {
        use crate::display::{ContentViewportPx, DisplayGeometrySnapshot, DisplayRectPx};

        // Portrait 1200x2600 @ 200% DPI VDD encoded at 1034x2240:
        // - v0.8.3+ negotiated (`logical_delta_mode = true`) sends logical points -> 2.0x DPI scale.
        // - Legacy v0.8.1/v0.8.2 (`logical_delta_mode = false`) sends encoded-video px (`dx` across
        //   1034 encoded width) -> 1200 / 1034 ≈ 1.16054x (NEVER 2.0x, preventing 1.723x jump!).
        let vdd_rect = DisplayRectPx::new(3840, 2160, 1200, 2600);
        let geom = DisplayGeometrySnapshot {
            epoch: 1,
            stable_device_id: "dev:vdd-portrait".into(),
            device_name: r"\\.\DISPLAY3".into(),
            display_id: "virtual".into(),
            desktop_epoch: 1,
            monitor_rect_px: vdd_rect,
            work_area_px: vdd_rect,
            virtual_desktop_rect_px: DisplayRectPx::new(0, 0, 5040, 4760),
            dpi_x: 192,
            dpi_y: 192,
            dpi_percent: 200,
            rotation: 90,
            capture_rect_px: vdd_rect,
            encoded_size: (1034, 2240),
            content_viewport: ContentViewportPx::full(1034, 2240),
            is_primary: false,
            is_virtual: true,
        };

        let (neg_sx, neg_sy) = desktop_delta_scale_xy(Some(&geom), true);
        assert!((neg_sx - 2.0).abs() < 1e-9 && (neg_sy - 2.0).abs() < 1e-9);

        let (leg_sx, leg_sy) = desktop_delta_scale_xy(Some(&geom), false);
        assert!(
            (leg_sx - (1200.0 / 1034.0)).abs() < 1e-9,
            "expected 1200/1034 ≈ 1.16054, got {leg_sx}"
        );
        assert!(
            (leg_sy - (2600.0 / 2240.0)).abs() < 1e-9,
            "expected 2600/2240 ≈ 1.16071, got {leg_sy}"
        );
        assert!(
            (leg_sx - 2.0).abs() > 0.8,
            "legacy mode must NEVER scale by 2.0x DPI"
        );

        // Moving full 1034 encoded pixels from left edge (3840) in legacy mode lands on right edge (5039)!
        let t0 = Instant::now();
        let mut vc_leg = VirtualCursorState::new();
        let mut acc_leg = RelativeMouseAccumulator::new();
        let (mv_leg, px_leg, _) = plan_pointer_delta_dispatch_with_mode(
            1034.0,
            2240.0,
            false,
            false,
            false,
            Some((3840, 2160)),
            vdd_rect.to_tuple(),
            Some(&geom),
            false,
            &mut vc_leg,
            &mut acc_leg,
            t0,
        );
        assert_eq!(px_leg, Some((5039, 4759)));
        assert_eq!(
            mv_leg,
            PlannedMouseMove::DesktopAbsolute {
                screen_x: 5039,
                screen_y: 4759,
            }
        );

        // Moving 100 logical points from (3840, 2160) in negotiated v0.8.3+ mode advances +200 physical px!
        let mut vc_neg = VirtualCursorState::new();
        let mut acc_neg = RelativeMouseAccumulator::new();
        let (_, px_neg, _) = plan_pointer_delta_dispatch_with_mode(
            100.0,
            50.0,
            false,
            false,
            false,
            Some((3840, 2160)),
            vdd_rect.to_tuple(),
            Some(&geom),
            true,
            &mut vc_neg,
            &mut acc_neg,
            t0,
        );
        assert_eq!(px_neg, Some((4040, 2260)));
    }

    #[test]
    fn off_display_reentry_and_use_current_pos_button_anchor_prevent_split_brain_and_lag() {
        let vdd_bounds = (3840, 2160, 1200, 2600);
        let t0 = Instant::now();
        let mut vc = VirtualCursorState::new();

        // Park remote cursor at (4100, 2800) on VDD.
        vc.sync_absolute(4100.0, 2800.0, vdd_bounds, t0);

        // 1. Fresh synthetic cursor within 60ms differs from lagging GetCursorPos() (4080, 2790) by >1px:
        //    plan_use_current_pos_button_anchor MUST prepend move to (4100, 2800)!
        assert_eq!(
            plan_use_current_pos_button_anchor(
                &mut vc,
                Some((4080, 2790)),
                vdd_bounds,
                t0 + Duration::from_millis(12),
            ),
            Some((4100, 2800))
        );
        // Within <=1px tolerance, no redundant pre-click move is emitted.
        assert_eq!(
            plan_use_current_pos_button_anchor(
                &mut vc,
                Some((4099, 2801)),
                vdd_bounds,
                t0 + Duration::from_millis(12),
            ),
            None
        );

        // 2. Physical cursor wanders onto Primary monitor (200, 200) after 500ms (> 60ms grace):
        //    BOTH relative delta re-entry AND `use_current_pos: true` click MUST resume from
        //    cached (4100, 2800) instead of warping to VDD center (4440, 3460)!
        let later = t0 + Duration::from_millis(500);
        assert_eq!(
            plan_use_current_pos_button_anchor(&mut vc, Some((200, 200)), vdd_bounds, later),
            Some((4100, 2800))
        );
        let (pt_after_delta, should_send) = vc.apply_delta_f64(
            Some((200, 200)),
            15.0,
            -10.0,
            vdd_bounds,
            later + Duration::from_secs(1),
        );
        assert!(should_send);
        assert_eq!(pt_after_delta, (4115, 2790));

        // 3. BoundedInputQueue NEVER coalesces DefaultOnly and WinlogonOnly commands across policies.
        let mut q = BoundedInputQueue::new(16);
        let pkt = FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: 0,
            aux: 1,
            f0: 4.0,
            f1: 4.0,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        assert!(q.push(InputWorkerCmd::FastInput {
            pkt,
            monitor_bounds: vdd_bounds,
            geometry: None,
            desktop_epoch: Some(1),
            desktop_policy: crate::lock_screen::DesktopSwitchPolicy::DefaultOnly,
        }));
        assert!(q.push(InputWorkerCmd::FastInput {
            pkt,
            monitor_bounds: vdd_bounds,
            geometry: None,
            desktop_epoch: Some(1),
            desktop_policy: crate::lock_screen::DesktopSwitchPolicy::WinlogonOnly,
        }));
        assert_eq!(q.stats.depth, 2);
    }

    #[test]
    fn fast_input_pointer_button_and_key_match_control_input_1_to_1() {
        let bounds = (0, 0, 1920, 1080);

        // 1. PointerButton (op=6): Left/Right/Middle, down/up, absolute & use_current_pos.
        for &(button, down, use_current_pos, x_norm, y_norm) in &[
            (MouseButton::Left, true, false, 0.25f32, 0.75f32),
            (MouseButton::Right, false, false, 0.50f32, 0.50f32),
            (MouseButton::Middle, true, true, 0.10f32, 0.20f32),
        ] {
            let pkt =
                FastInputPacket::pointer_button(x_norm, y_norm, button, down, use_current_pos);
            assert_eq!(pkt.op, FastInputOp::PointerButton as u8);
            let decoded = pkt.decode_pointer_button().expect("decode PointerButton");
            let expected = InputEvent::PointerButton {
                x_norm,
                y_norm,
                button,
                down,
                use_current_pos,
            };
            assert_eq!(decoded, expected);

            let mut vc_fast = VirtualCursorState::default();
            let mut vc_ctrl = VirtualCursorState::default();
            let mut rel_fast = RelativeMouseAccumulator::default();
            let mut rel_ctrl = RelativeMouseAccumulator::default();
            let res_fast = dispatch_fast_input_with_state_and_geometry(
                &pkt,
                bounds,
                &mut vc_fast,
                &mut rel_fast,
                None,
                false,
            );
            let res_ctrl = dispatch_input_event_with_state_and_geometry(
                &expected,
                bounds,
                &mut vc_ctrl,
                &mut rel_ctrl,
                None,
                false,
            );
            assert_eq!(res_fast, res_ctrl);
        }

        // 2. Key (op=7): mac_keycode + full 32-bit modifiers (low/high 16-bit split) + down/up.
        for &(mac_keycode, modifiers, down) in &[
            (0u16, 0u32, true),
            (36u16, 0x001F_0001u32, true),
            (53u16, 0xDEAD_BEEFu32, false),
        ] {
            let pkt = FastInputPacket::key(mac_keycode, modifiers, down);
            assert_eq!(pkt.op, FastInputOp::Key as u8);
            let decoded = pkt.decode_key().expect("decode Key");
            let expected = InputEvent::Key {
                mac_keycode,
                modifiers,
                down,
            };
            assert_eq!(decoded, expected);

            let mut vc_fast = VirtualCursorState::default();
            let mut vc_ctrl = VirtualCursorState::default();
            let mut rel_fast = RelativeMouseAccumulator::default();
            let mut rel_ctrl = RelativeMouseAccumulator::default();
            let res_fast = dispatch_fast_input_with_state_and_geometry(
                &pkt,
                bounds,
                &mut vc_fast,
                &mut rel_fast,
                None,
                false,
            );
            let res_ctrl = dispatch_input_event_with_state_and_geometry(
                &expected,
                bounds,
                &mut vc_ctrl,
                &mut rel_ctrl,
                None,
                false,
            );
            assert_eq!(res_fast, res_ctrl);
        }
    }
}
