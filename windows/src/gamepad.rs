//! Cross-platform virtual gamepad abstraction, pure Xbox 360 / DualShock 4 report conversion,
//! 30Hz rumble throttling with immediate zero-stop pass-through, and native Windows ViGEmBus
//! driver integration (`vigem-client`).
//!
//! Pure report mapping, rumble throttling, `GamepadBackend`, `GamepadManager`, and
//! `SimulatedGamepadBackend` compile and are unit-tested on all platforms (including macOS CI).
//! The live kernel bus backend (`VigemGamepadBackend`) is gated behind `#[cfg(windows)]`.

use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use vela_protocol::{
    ControlMessage, GAMEPAD_BTN_BACK, GAMEPAD_BTN_DPAD_DOWN, GAMEPAD_BTN_DPAD_LEFT,
    GAMEPAD_BTN_DPAD_RIGHT, GAMEPAD_BTN_DPAD_UP, GAMEPAD_BTN_EAST, GAMEPAD_BTN_GUIDE,
    GAMEPAD_BTN_LEFT_SHOULDER, GAMEPAD_BTN_LEFT_THUMB, GAMEPAD_BTN_NORTH,
    GAMEPAD_BTN_RIGHT_SHOULDER, GAMEPAD_BTN_RIGHT_THUMB, GAMEPAD_BTN_SOUTH, GAMEPAD_BTN_START,
    GAMEPAD_BTN_TOUCHPAD, GAMEPAD_BTN_WEST, GAMEPAD_MAX_SLOTS, GamepadKind, GamepadState,
};

/// Official ViGEmBus driver release page opened by the Windows Host UI install guide.
pub const VIGEMBUS_DOWNLOAD_URL: &str = "https://github.com/nefarius/ViGEmBus/releases/latest";

/// Honest user-facing diagnostic returned when ViGEmBus is not installed on Windows.
pub const VIGEMBUS_MISSING_MESSAGE: &str =
    "Windows 主机未安装 ViGEmBus 虚拟手柄驱动，请在 Vela Windows 主机端点击安装指引";

/// Honest user-facing diagnostic returned when the `ViGEmBus` service registry entry exists
/// (e.g., disabled, stopped, or pending reboot after driver uninstall/upgrade) but the live
/// kernel bus interface cannot be opened (`bus not found`).
pub const VIGEMBUS_INACTIVE_MESSAGE: &str =
    "Windows ViGEmBus 驱动未运行或已禁用，请在 Windows 端修复/重装 ViGEmBus 驱动或重启主机";

/// Selects an honest user-facing ViGEmBus diagnostic distinguishing a missing driver from an
/// installed-but-inactive/disabled service entry.
pub fn format_vigembus_unavailable_message(service_registered: bool) -> &'static str {
    if service_registered {
        VIGEMBUS_INACTIVE_MESSAGE
    } else {
        VIGEMBUS_MISSING_MESSAGE
    }
}

/// Default rumble pulse duration (ms) emitted for non-zero ViGEmBus motor updates.
/// Paired with [`RUMBLE_DEDUP_WINDOW`] (200ms) so sustained vibration refreshes smoothly before expiry.
pub const RUMBLE_DEFAULT_DURATION_MS: u16 = 300;

/// Minimum spacing between non-zero rumble updates (~30Hz max rate).
pub const RUMBLE_MIN_INTERVAL: Duration = Duration::from_millis(33);

/// Deduplication window for identical non-zero `(large_motor, small_motor)` rumble updates.
pub const RUMBLE_DEDUP_WINDOW: Duration = Duration::from_millis(200);

/// Analog trigger threshold above which DualShock 4 digital L2/R2 button bits assert.
pub const DS4_TRIGGER_DIGITAL_THRESHOLD: u8 = 12;

// --- XInput (Xbox 360) button bitmask constants matching `vigem_client::XButtons` ---
pub const X360_BTN_DPAD_UP: u16 = 0x0001;
pub const X360_BTN_DPAD_DOWN: u16 = 0x0002;
pub const X360_BTN_DPAD_LEFT: u16 = 0x0004;
pub const X360_BTN_DPAD_RIGHT: u16 = 0x0008;
pub const X360_BTN_START: u16 = 0x0010;
pub const X360_BTN_BACK: u16 = 0x0020;
pub const X360_BTN_LEFT_THUMB: u16 = 0x0040;
pub const X360_BTN_RIGHT_THUMB: u16 = 0x0080;
pub const X360_BTN_LEFT_SHOULDER: u16 = 0x0100;
pub const X360_BTN_RIGHT_SHOULDER: u16 = 0x0200;
pub const X360_BTN_GUIDE: u16 = 0x0400;
pub const X360_BTN_A: u16 = 0x1000;
pub const X360_BTN_B: u16 = 0x2000;
pub const X360_BTN_X: u16 = 0x4000;
pub const X360_BTN_Y: u16 = 0x8000;

// --- DualShock 4 HID report button / HAT / special bitmask constants (`ViGEm/Common.h`) ---
pub const DS4_HAT_NORTH: u16 = 0x0;
pub const DS4_HAT_NORTHEAST: u16 = 0x1;
pub const DS4_HAT_EAST: u16 = 0x2;
pub const DS4_HAT_SOUTHEAST: u16 = 0x3;
pub const DS4_HAT_SOUTH: u16 = 0x4;
pub const DS4_HAT_SOUTHWEST: u16 = 0x5;
pub const DS4_HAT_WEST: u16 = 0x6;
pub const DS4_HAT_NORTHWEST: u16 = 0x7;
pub const DS4_HAT_NONE: u16 = 0x8;

pub const DS4_BTN_SQUARE: u16 = 1 << 4;
pub const DS4_BTN_CROSS: u16 = 1 << 5;
pub const DS4_BTN_CIRCLE: u16 = 1 << 6;
pub const DS4_BTN_TRIANGLE: u16 = 1 << 7;
pub const DS4_BTN_SHOULDER_LEFT: u16 = 1 << 8;
pub const DS4_BTN_SHOULDER_RIGHT: u16 = 1 << 9;
pub const DS4_BTN_TRIGGER_LEFT: u16 = 1 << 10;
pub const DS4_BTN_TRIGGER_RIGHT: u16 = 1 << 11;
pub const DS4_BTN_SHARE: u16 = 1 << 12;
pub const DS4_BTN_OPTIONS: u16 = 1 << 13;
pub const DS4_BTN_THUMB_LEFT: u16 = 1 << 14;
pub const DS4_BTN_THUMB_RIGHT: u16 = 1 << 15;

pub const DS4_SPECIAL_PS: u8 = 1 << 0;
pub const DS4_SPECIAL_TOUCHPAD: u8 = 1 << 1;

/// Status returned after attempting to attach or detach a virtual gamepad slot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GamepadStatusSnapshot {
    pub slot: u8,
    pub connected: bool,
    pub driver_ready: bool,
    pub kind: GamepadKind,
    pub message: String,
}

impl GamepadStatusSnapshot {
    /// Converts this snapshot into the Stream 0 `ControlMessage::GamepadStatus`.
    pub fn to_control_message(&self) -> ControlMessage {
        ControlMessage::GamepadStatus {
            slot: self.slot,
            connected: self.connected,
            driver_ready: self.driver_ready,
            kind: self.kind,
            message: self.message.clone(),
        }
    }
}

/// Throttled dual-motor vibration/rumble event emitted by a virtual controller target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GamepadRumbleEvent {
    pub slot: u8,
    pub large_motor: u8,
    pub small_motor: u8,
    pub duration_ms: u16,
}

impl GamepadRumbleEvent {
    /// Converts this rumble update into the Stream 0 `ControlMessage::GamepadRumble`.
    pub fn to_control_message(&self) -> ControlMessage {
        ControlMessage::GamepadRumble {
            slot: self.slot,
            large_motor: self.large_motor,
            small_motor: self.small_motor,
            duration_ms: self.duration_ms,
        }
    }
}

/// Summary of an actively attached virtual gamepad slot exposed to the Windows Host UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ActiveGamepadSummary {
    pub slot: u8,
    pub kind: GamepadKind,
    pub name: String,
}

/// Platform-neutral Xbox 360 (`XINPUT_GAMEPAD` / `vigem_client::XGamepad`) mapped report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct X360MappedReport {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
}

/// Platform-neutral Sony DualShock 4 (`DS4_REPORT` / `vigem_client::DS4Report`) mapped report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ds4MappedReport {
    pub thumb_lx: u8,
    pub thumb_ly: u8,
    pub thumb_rx: u8,
    pub thumb_ry: u8,
    pub buttons: u16,
    pub special: u8,
    pub trigger_l: u8,
    pub trigger_r: u8,
}

impl Default for Ds4MappedReport {
    fn default() -> Self {
        Self {
            thumb_lx: 0x80,
            thumb_ly: 0x80,
            thumb_rx: 0x80,
            thumb_ry: 0x80,
            buttons: DS4_HAT_NONE,
            special: 0,
            trigger_l: 0,
            trigger_r: 0,
        }
    }
}

/// Maps a canonical `[-1.0, +1.0]` thumbstick axis to signed 16-bit XInput range (`-32768..=32767`).
/// Non-finite floats sanitize to `0`; `+1.0` maps to `+32767` and `-1.0` maps to `-32768`.
#[inline]
pub fn axis_f32_to_i16(v: f32) -> i16 {
    if !v.is_finite() {
        return 0;
    }
    let clamped = v.clamp(-1.0, 1.0);
    if clamped >= 0.0 {
        (clamped * 32767.0).round().clamp(0.0, 32767.0) as i16
    } else {
        (clamped * 32768.0).round().clamp(-32768.0, 0.0) as i16
    }
}

/// Maps a normalized `[-1.0, +1.0]` axis to unsigned 8-bit DS4 range (`0..=255`, center `128`).
/// Non-finite floats sanitize to `128`; `-1.0 -> 0`, `0.0 -> 128`, `+1.0 -> 255`.
#[inline]
pub fn axis_f32_to_u8(v: f32) -> u8 {
    if !v.is_finite() {
        return 128;
    }
    let clamped = v.clamp(-1.0, 1.0);
    if clamped >= 0.0 {
        (128.0 + clamped * 127.0).round().clamp(128.0, 255.0) as u8
    } else {
        (128.0 + clamped * 128.0).round().clamp(0.0, 128.0) as u8
    }
}

/// Converts canonical Vela [`GamepadState`] into an Xbox 360 (`XInput`) report.
///
/// Maps all 15 XInput buttons (explicitly excluding `GAMEPAD_BTN_TOUCHPAD`), keeps `+1.0` as
/// UP/RIGHT (`+32767`), and forwards `lt`/`rt` analog triggers verbatim.
pub fn to_x360_report(state: &GamepadState) -> X360MappedReport {
    let b = state.buttons;
    let mut out: u16 = 0;
    if (b & GAMEPAD_BTN_DPAD_UP) != 0 {
        out |= X360_BTN_DPAD_UP;
    }
    if (b & GAMEPAD_BTN_DPAD_DOWN) != 0 {
        out |= X360_BTN_DPAD_DOWN;
    }
    if (b & GAMEPAD_BTN_DPAD_LEFT) != 0 {
        out |= X360_BTN_DPAD_LEFT;
    }
    if (b & GAMEPAD_BTN_DPAD_RIGHT) != 0 {
        out |= X360_BTN_DPAD_RIGHT;
    }
    if (b & GAMEPAD_BTN_START) != 0 {
        out |= X360_BTN_START;
    }
    if (b & GAMEPAD_BTN_BACK) != 0 {
        out |= X360_BTN_BACK;
    }
    if (b & GAMEPAD_BTN_LEFT_THUMB) != 0 {
        out |= X360_BTN_LEFT_THUMB;
    }
    if (b & GAMEPAD_BTN_RIGHT_THUMB) != 0 {
        out |= X360_BTN_RIGHT_THUMB;
    }
    if (b & GAMEPAD_BTN_LEFT_SHOULDER) != 0 {
        out |= X360_BTN_LEFT_SHOULDER;
    }
    if (b & GAMEPAD_BTN_RIGHT_SHOULDER) != 0 {
        out |= X360_BTN_RIGHT_SHOULDER;
    }
    if (b & GAMEPAD_BTN_GUIDE) != 0 {
        out |= X360_BTN_GUIDE;
    }
    // `GAMEPAD_BTN_TOUCHPAD` (0x0800) has no XInput equivalent and is intentionally excluded.
    let _ = GAMEPAD_BTN_TOUCHPAD;
    if (b & GAMEPAD_BTN_SOUTH) != 0 {
        out |= X360_BTN_A;
    }
    if (b & GAMEPAD_BTN_EAST) != 0 {
        out |= X360_BTN_B;
    }
    if (b & GAMEPAD_BTN_WEST) != 0 {
        out |= X360_BTN_X;
    }
    if (b & GAMEPAD_BTN_NORTH) != 0 {
        out |= X360_BTN_Y;
    }

    X360MappedReport {
        buttons: out,
        left_trigger: state.lt,
        right_trigger: state.rt,
        thumb_lx: axis_f32_to_i16(state.lx),
        thumb_ly: axis_f32_to_i16(state.ly),
        thumb_rx: axis_f32_to_i16(state.rx),
        thumb_ry: axis_f32_to_i16(state.ry),
    }
}

/// Converts the 4 canonical D-Pad bits into DualShock 4's 8-way HAT enum (`0..=7`, `8` = None).
/// Opposing pairs (`UP+DOWN` or `LEFT+RIGHT`) cancel cleanly via SOCD-neutral so conflicting
/// directions resolve to `DS4_HAT_NONE` (`8`) instead of corrupting the HID bitfield.
pub fn map_dpad_to_ds4_hat(buttons: u16) -> u16 {
    let raw_up = (buttons & GAMEPAD_BTN_DPAD_UP) != 0;
    let raw_down = (buttons & GAMEPAD_BTN_DPAD_DOWN) != 0;
    let raw_left = (buttons & GAMEPAD_BTN_DPAD_LEFT) != 0;
    let raw_right = (buttons & GAMEPAD_BTN_DPAD_RIGHT) != 0;

    let up = raw_up && !raw_down;
    let down = raw_down && !raw_up;
    let left = raw_left && !raw_right;
    let right = raw_right && !raw_left;

    match (up, right, down, left) {
        (true, false, false, false) => DS4_HAT_NORTH,
        (true, true, false, false) => DS4_HAT_NORTHEAST,
        (false, true, false, false) => DS4_HAT_EAST,
        (false, true, true, false) => DS4_HAT_SOUTHEAST,
        (false, false, true, false) => DS4_HAT_SOUTH,
        (false, false, true, true) => DS4_HAT_SOUTHWEST,
        (false, false, false, true) => DS4_HAT_WEST,
        (true, false, false, true) => DS4_HAT_NORTHWEST,
        _ => DS4_HAT_NONE,
    }
}

/// Converts canonical Vela [`GamepadState`] into a Sony DualShock 4 (`DS4Report`) report.
///
/// Note on DS4 thumbstick Y-axis inversion: DualShock 4 HID reports use `0` for UP and `255`
/// for DOWN (`128` center), whereas Vela's canonical axis uses `+1.0` = UP and `-1.0` = DOWN.
pub fn to_ds4_report(state: &GamepadState) -> Ds4MappedReport {
    let b = state.buttons;
    let mut out: u16 = map_dpad_to_ds4_hat(b);

    if (b & GAMEPAD_BTN_WEST) != 0 {
        out |= DS4_BTN_SQUARE;
    }
    if (b & GAMEPAD_BTN_SOUTH) != 0 {
        out |= DS4_BTN_CROSS;
    }
    if (b & GAMEPAD_BTN_EAST) != 0 {
        out |= DS4_BTN_CIRCLE;
    }
    if (b & GAMEPAD_BTN_NORTH) != 0 {
        out |= DS4_BTN_TRIANGLE;
    }
    if (b & GAMEPAD_BTN_LEFT_SHOULDER) != 0 {
        out |= DS4_BTN_SHOULDER_LEFT;
    }
    if (b & GAMEPAD_BTN_RIGHT_SHOULDER) != 0 {
        out |= DS4_BTN_SHOULDER_RIGHT;
    }
    if state.lt > DS4_TRIGGER_DIGITAL_THRESHOLD {
        out |= DS4_BTN_TRIGGER_LEFT;
    }
    if state.rt > DS4_TRIGGER_DIGITAL_THRESHOLD {
        out |= DS4_BTN_TRIGGER_RIGHT;
    }
    if (b & GAMEPAD_BTN_BACK) != 0 {
        out |= DS4_BTN_SHARE;
    }
    if (b & GAMEPAD_BTN_START) != 0 {
        out |= DS4_BTN_OPTIONS;
    }
    if (b & GAMEPAD_BTN_LEFT_THUMB) != 0 {
        out |= DS4_BTN_THUMB_LEFT;
    }
    if (b & GAMEPAD_BTN_RIGHT_THUMB) != 0 {
        out |= DS4_BTN_THUMB_RIGHT;
    }

    let mut special: u8 = 0;
    if (b & GAMEPAD_BTN_GUIDE) != 0 {
        special |= DS4_SPECIAL_PS;
    }
    if (b & GAMEPAD_BTN_TOUCHPAD) != 0 {
        special |= DS4_SPECIAL_TOUCHPAD;
    }

    Ds4MappedReport {
        thumb_lx: axis_f32_to_u8(state.lx),
        thumb_ly: axis_f32_to_u8(-state.ly),
        thumb_rx: axis_f32_to_u8(state.rx),
        thumb_ry: axis_f32_to_u8(-state.ry),
        buttons: out,
        special,
        trigger_l: state.lt,
        trigger_r: state.rt,
    }
}

/// Rate limiter and deduplicator for virtual gamepad motor vibration updates.
///
/// Safety guarantees:
/// - The first transition from active vibration (`large_motor > 0 || small_motor > 0`) to zero
///   stop (`0, 0`) ALWAYS passes through immediately (0ms latency, never throttled) with
///   `duration_ms = 0`, preventing stuck vibration on Android.
/// - Initial idle `(0, 0)` notifications (before any non-zero vibration occurred) and consecutive
///   redundant `(0, 0)` notifications are suppressed so idle 60–120Hz `XInputSetState(0, 0)`
///   polling never floods Stream 0 or `Vibrator.cancel()`.
/// - Identical non-zero `(large, small)` updates within `200ms` are deduplicated, then re-emitted
///   at `>= 200ms` as keepalives for `300ms` vibration pulses.
/// - Distinct non-zero updates are throttled to max 30Hz (`>= 33ms` interval).
#[derive(Clone, Debug)]
pub struct RumbleThrottle {
    min_interval: Duration,
    dedup_window: Duration,
    default_duration_ms: u16,
    last_emitted_at: Option<Instant>,
    last_motors: Option<(u8, u8)>,
}

impl Default for RumbleThrottle {
    fn default() -> Self {
        Self::new()
    }
}

impl RumbleThrottle {
    pub fn new() -> Self {
        Self {
            min_interval: RUMBLE_MIN_INTERVAL,
            dedup_window: RUMBLE_DEDUP_WINDOW,
            default_duration_ms: RUMBLE_DEFAULT_DURATION_MS,
            last_emitted_at: None,
            last_motors: None,
        }
    }

    /// Evaluates one raw motor callback sample at `now` and returns a wire event when allowed.
    pub fn filter(
        &mut self,
        slot: u8,
        large_motor: u8,
        small_motor: u8,
        now: Instant,
    ) -> Option<GamepadRumbleEvent> {
        if large_motor == 0 && small_motor == 0 {
            if matches!(self.last_motors, None | Some((0, 0))) {
                self.last_motors = Some((0, 0));
                return None;
            }
            self.last_emitted_at = Some(now);
            self.last_motors = Some((0, 0));
            return Some(GamepadRumbleEvent {
                slot,
                large_motor: 0,
                small_motor: 0,
                duration_ms: 0,
            });
        }

        if let (Some(prev_at), Some(prev_motors)) = (self.last_emitted_at, self.last_motors) {
            let elapsed = now.saturating_duration_since(prev_at);
            if prev_motors == (large_motor, small_motor) {
                if elapsed < self.dedup_window {
                    return None;
                }
            } else if elapsed < self.min_interval {
                return None;
            }
        }

        self.last_emitted_at = Some(now);
        self.last_motors = Some((large_motor, small_motor));
        Some(GamepadRumbleEvent {
            slot,
            large_motor,
            small_motor,
            duration_ms: self.default_duration_ms,
        })
    }
}

/// Platform-neutral virtual gamepad driver interface implemented by `VigemGamepadBackend` on
/// Windows and `SimulatedGamepadBackend` for cross-platform unit & session integration tests.
pub trait GamepadBackend: Send + Sync {
    fn is_driver_installed(&self) -> bool;
    fn connect_slot(
        &self,
        slot: u8,
        kind: GamepadKind,
        rumble_tx: mpsc::Sender<GamepadRumbleEvent>,
    ) -> GamepadStatusSnapshot;
    fn disconnect_slot(&self, slot: u8);
    fn update_state(&self, state: &GamepadState);
    fn disconnect_all(&self);
}

/// Probes whether ViGEmBus is live and ready on this machine without holding an idle driver handle.
///
/// On Windows, verifies real kernel bus end-state via `vigem_client::Client::connect()` (dropping
/// the handle immediately) rather than trusting stale/disabled `Services\ViGEmBus` registry keys.
/// Always returns `false` on non-Windows targets.
pub fn probe_vigembus_installed() -> bool {
    #[cfg(windows)]
    {
        vigem_impl::probe_vigembus_installed_win32()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// High-level gamepad coordinator shared by `LiveWindowsPlatform`, session handlers, and Host UI.
pub struct GamepadManager {
    backend: Arc<dyn GamepadBackend>,
    active_slots: Mutex<BTreeMap<u8, ActiveGamepadSummary>>,
}

impl GamepadManager {
    /// Creates the default platform backend (`VigemGamepadBackend` on Windows, honest unavailable
    /// backend on non-Windows).
    pub fn new_default() -> Self {
        #[cfg(windows)]
        let backend: Arc<dyn GamepadBackend> = Arc::new(VigemGamepadBackend::new());
        #[cfg(not(windows))]
        let backend: Arc<dyn GamepadBackend> = Arc::new(SimulatedGamepadBackend::new(false));
        Self::with_backend(backend)
    }

    /// Creates a manager backed by an explicit [`GamepadBackend`] (used in tests).
    pub fn with_backend(backend: Arc<dyn GamepadBackend>) -> Self {
        Self {
            backend,
            active_slots: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn is_driver_installed(&self) -> bool {
        self.backend.is_driver_installed()
    }

    pub fn connect_slot(
        &self,
        slot: u8,
        kind: GamepadKind,
        name: String,
        rumble_tx: mpsc::Sender<GamepadRumbleEvent>,
    ) -> GamepadStatusSnapshot {
        let status = self.backend.connect_slot(slot, kind, rumble_tx);
        if let Ok(mut slots) = self.active_slots.lock() {
            if status.connected {
                let display_name = if name.trim().is_empty() {
                    match kind {
                        GamepadKind::Xbox360 => "Xbox 360 Controller".to_string(),
                        GamepadKind::DualShock4 => "DualShock 4".to_string(),
                    }
                } else {
                    name
                };
                slots.insert(
                    slot,
                    ActiveGamepadSummary {
                        slot,
                        kind,
                        name: display_name,
                    },
                );
            } else {
                slots.remove(&slot);
            }
        }
        status
    }

    pub fn disconnect_slot(&self, slot: u8) -> GamepadStatusSnapshot {
        self.backend.disconnect_slot(slot);
        let prev_kind = self
            .active_slots
            .lock()
            .ok()
            .and_then(|mut slots| slots.remove(&slot))
            .map(|s| s.kind)
            .unwrap_or_default();
        GamepadStatusSnapshot {
            slot,
            connected: false,
            driver_ready: self.backend.is_driver_installed(),
            kind: prev_kind,
            message: String::new(),
        }
    }

    pub fn update_state(&self, state: &GamepadState) {
        self.backend.update_state(state);
    }

    /// Sends a neutral zeroed report to every currently connected virtual gamepad slot without
    /// unplugging them (e.g. on `Win+L` lock transitions / `release_all_keys()` so held buttons,
    /// triggers, or thumbsticks never remain stuck across lock/unlock).
    pub fn reset_all_neutral(&self) {
        let connected_slots: Vec<u8> = self
            .active_slots
            .lock()
            .map(|slots| slots.keys().copied().collect())
            .unwrap_or_default();
        for slot in connected_slots {
            self.backend.update_state(&GamepadState {
                slot,
                buttons: 0,
                lx: 0.0,
                ly: 0.0,
                rx: 0.0,
                ry: 0.0,
                lt: 0,
                rt: 0,
            });
        }
    }

    pub fn disconnect_all(&self) {
        if let Ok(mut slots) = self.active_slots.lock() {
            slots.clear();
        }
        self.backend.disconnect_all();
    }

    pub fn active_gamepads(&self) -> Vec<ActiveGamepadSummary> {
        self.active_slots
            .lock()
            .map(|slots| slots.values().cloned().collect())
            .unwrap_or_default()
    }
}

impl Drop for GamepadManager {
    fn drop(&mut self) {
        self.disconnect_all();
    }
}

/// Recorded state for one slot in [`SimulatedGamepadBackend`].
#[derive(Clone, Debug)]
struct SimulatedSlot {
    kind: GamepadKind,
    rumble_tx: mpsc::Sender<GamepadRumbleEvent>,
    throttle: RumbleThrottle,
    last_state: GamepadState,
}

/// Cross-platform in-memory [`GamepadBackend`] for macOS/Linux builds and deterministic unit/E2E
/// tests. Records attached slots, applied reports, synthetic rumble callbacks, and neutral zeroing
/// on slot/session disconnect.
pub struct SimulatedGamepadBackend {
    driver_installed: bool,
    inner: Mutex<SimulatedBackendInner>,
}

#[derive(Default)]
struct SimulatedBackendInner {
    slots: BTreeMap<u8, SimulatedSlot>,
    applied_states: Vec<GamepadState>,
    zeroed_disconnects: Vec<(u8, GamepadKind)>,
    disconnect_all_calls: usize,
}

impl SimulatedGamepadBackend {
    pub fn new(driver_installed: bool) -> Self {
        Self {
            driver_installed,
            inner: Mutex::new(SimulatedBackendInner::default()),
        }
    }

    /// Injects a synthetic ViGEmBus motor notification for `slot`, passing through `RumbleThrottle`
    /// and forwarding non-blockingly (`try_send`) to the slot's registered `rumble_tx`.
    pub fn inject_rumble(
        &self,
        slot: u8,
        large_motor: u8,
        small_motor: u8,
        now: Instant,
    ) -> Option<GamepadRumbleEvent> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.slots.get_mut(&slot)?;
        let ev = entry.throttle.filter(slot, large_motor, small_motor, now)?;
        let _ = entry.rumble_tx.try_send(ev);
        Some(ev)
    }

    pub fn connected_slots(&self) -> Vec<(u8, GamepadKind)> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .slots
            .iter()
            .map(|(&slot, s)| (slot, s.kind))
            .collect()
    }

    pub fn applied_states(&self) -> Vec<GamepadState> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .applied_states
            .clone()
    }

    pub fn zeroed_disconnects(&self) -> Vec<(u8, GamepadKind)> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .zeroed_disconnects
            .clone()
    }

    pub fn disconnect_all_calls(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .disconnect_all_calls
    }
}

impl GamepadBackend for SimulatedGamepadBackend {
    fn is_driver_installed(&self) -> bool {
        self.driver_installed
    }

    fn connect_slot(
        &self,
        slot: u8,
        kind: GamepadKind,
        rumble_tx: mpsc::Sender<GamepadRumbleEvent>,
    ) -> GamepadStatusSnapshot {
        if slot >= GAMEPAD_MAX_SLOTS {
            return GamepadStatusSnapshot {
                slot,
                connected: false,
                driver_ready: self.driver_installed,
                kind,
                message: format!("手柄槽位超出范围 (slot={slot}, max={GAMEPAD_MAX_SLOTS})"),
            };
        }
        if !self.driver_installed {
            return GamepadStatusSnapshot {
                slot,
                connected: false,
                driver_ready: false,
                kind,
                message: VIGEMBUS_MISSING_MESSAGE.to_string(),
            };
        }

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = guard.slots.remove(&slot)
            && prev.kind != kind
        {
            guard.applied_states.push(GamepadState {
                slot,
                ..Default::default()
            });
            guard.zeroed_disconnects.push((slot, prev.kind));
        }
        guard.slots.insert(
            slot,
            SimulatedSlot {
                kind,
                rumble_tx,
                throttle: RumbleThrottle::new(),
                last_state: GamepadState {
                    slot,
                    ..Default::default()
                },
            },
        );
        GamepadStatusSnapshot {
            slot,
            connected: true,
            driver_ready: true,
            kind,
            message: "ViGEmBus ready".to_string(),
        }
    }

    fn disconnect_slot(&self, slot: u8) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = guard.slots.remove(&slot) {
            let neutral = GamepadState {
                slot,
                ..Default::default()
            };
            guard.applied_states.push(neutral);
            guard.zeroed_disconnects.push((slot, prev.kind));
        }
    }

    fn update_state(&self, state: &GamepadState) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = guard.slots.get_mut(&state.slot) {
            slot.last_state = *state;
            // Exercise pure report conversion on every state update in simulation too.
            match slot.kind {
                GamepadKind::Xbox360 => {
                    let _ = to_x360_report(state);
                }
                GamepadKind::DualShock4 => {
                    let _ = to_ds4_report(state);
                }
            }
            guard.applied_states.push(*state);
        }
    }

    fn disconnect_all(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.disconnect_all_calls += 1;
        let active: Vec<(u8, GamepadKind)> = guard
            .slots
            .iter()
            .map(|(&slot, s)| (slot, s.kind))
            .collect();
        guard.slots.clear();
        for (slot, kind) in active {
            guard.applied_states.push(GamepadState {
                slot,
                ..Default::default()
            });
            guard.zeroed_disconnects.push((slot, kind));
        }
    }
}

/// Maximum queued ViGEmBus updates per burst on the dedicated OS worker thread.
#[cfg_attr(not(windows), allow(dead_code))]
const VIGEM_WORKER_QUEUE_CAP: usize = 64;

/// Returns `true` if any analog stick or trigger returned to neutral `0` between `prev` and `next`,
/// marking an edge that must never be dropped or overwritten during coalescing.
#[inline]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn gamepad_analog_returned_to_zero(prev: &GamepadState, next: &GamepadState) -> bool {
    (prev.lx != 0.0 && next.lx == 0.0)
        || (prev.ly != 0.0 && next.ly == 0.0)
        || (prev.rx != 0.0 && next.rx == 0.0)
        || (prev.ry != 0.0 && next.ry == 0.0)
        || (prev.lt != 0 && next.lt == 0)
        || (prev.rt != 0 && next.rt == 0)
}

#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct QueuedGamepadUpdate {
    pub state: GamepadState,
    pub edge: bool,
}

/// Bounded coalescing queue feeding the dedicated Windows ViGEmBus OS worker thread.
///
/// - Discrete button changes, neutral resets, and analog return-to-zero edges are ALWAYS preserved
///   in exact FIFO order.
/// - Consecutive steady-analog updates on the same slot (identical button bitmask, no return-to-zero)
///   coalesce in-place to the latest sample so 5G packet bursts never stall or lag behind old stick
///   positions while ViGEmBus `DeviceIoControl` / `GetOverlappedResult` completes off-Tokio.
#[derive(Debug, Default)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct GamepadWorkerQueue {
    queue: VecDeque<QueuedGamepadUpdate>,
    last_enqueued: [Option<GamepadState>; GAMEPAD_MAX_SLOTS as usize],
}

#[cfg_attr(not(windows), allow(dead_code))]
impl GamepadWorkerQueue {
    pub(crate) fn enqueue(&mut self, state: GamepadState) {
        if state.slot >= GAMEPAD_MAX_SLOTS {
            return;
        }
        let idx = state.slot as usize;
        let is_edge = match self.last_enqueued[idx] {
            None => true,
            Some(prev) => {
                prev.buttons != state.buttons || gamepad_analog_returned_to_zero(&prev, &state)
            }
        };
        self.last_enqueued[idx] = Some(state);

        if !is_edge {
            for queued in self.queue.iter_mut().rev() {
                if queued.state.slot == state.slot {
                    if !queued.edge && queued.state.buttons == state.buttons {
                        queued.state = state;
                        return;
                    }
                    break;
                }
            }
        }

        if self.queue.len() >= VIGEM_WORKER_QUEUE_CAP {
            // Prefer evicting the oldest non-edge analog sample before ever touching a discrete edge.
            if let Some(pos) = self.queue.iter().position(|item| !item.edge) {
                self.queue.remove(pos);
            } else {
                self.queue.pop_front();
            }
        }
        self.queue.push_back(QueuedGamepadUpdate {
            state,
            edge: is_edge,
        });
    }

    pub(crate) fn pop_front(&mut self) -> Option<GamepadState> {
        self.queue.pop_front().map(|item| item.state)
    }

    pub(crate) fn clear_slot(&mut self, slot: u8) {
        if slot >= GAMEPAD_MAX_SLOTS {
            return;
        }
        self.queue.retain(|item| item.state.slot != slot);
        self.last_enqueued[slot as usize] = None;
    }

    pub(crate) fn clear_all(&mut self) {
        self.queue.clear();
        self.last_enqueued = [None; GAMEPAD_MAX_SLOTS as usize];
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.queue.len()
    }
}

/// Deduplicates quantized Xbox 360 / DualShock 4 wire reports per slot so identical sub-LSB float
/// stick changes never issue redundant kernel `DeviceIoControl` (`GetOverlappedResult`) calls.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) enum QuantizedGamepadReport {
    #[default]
    None,
    Xbox360(X360MappedReport),
    DualShock4(Ds4MappedReport),
}

#[cfg_attr(not(windows), allow(dead_code))]
impl QuantizedGamepadReport {
    pub(crate) fn update_x360(&mut self, report: X360MappedReport) -> bool {
        if *self == Self::Xbox360(report) {
            return false;
        }
        *self = Self::Xbox360(report);
        true
    }

    pub(crate) fn update_ds4(&mut self, report: Ds4MappedReport) -> bool {
        if *self == Self::DualShock4(report) {
            return false;
        }
        *self = Self::DualShock4(report);
        true
    }
}

#[cfg(windows)]
pub use vigem_impl::VigemGamepadBackend;

#[cfg(windows)]
mod vigem_impl {
    use super::*;
    use std::sync::Condvar;
    use std::thread::JoinHandle;
    use tracing::{debug, info, warn};

    impl From<X360MappedReport> for vigem_client::XGamepad {
        fn from(r: X360MappedReport) -> Self {
            Self {
                buttons: vigem_client::XButtons::from(r.buttons),
                left_trigger: r.left_trigger,
                right_trigger: r.right_trigger,
                thumb_lx: r.thumb_lx,
                thumb_ly: r.thumb_ly,
                thumb_rx: r.thumb_rx,
                thumb_ry: r.thumb_ry,
            }
        }
    }

    impl From<Ds4MappedReport> for vigem_client::DS4Report {
        fn from(r: Ds4MappedReport) -> Self {
            Self {
                thumb_lx: r.thumb_lx,
                thumb_ly: r.thumb_ly,
                thumb_rx: r.thumb_rx,
                thumb_ry: r.thumb_ry,
                buttons: r.buttons,
                special: r.special,
                trigger_l: r.trigger_l,
                trigger_r: r.trigger_r,
            }
        }
    }

    fn is_vigembus_service_registered() -> bool {
        use windows::Win32::Foundation::ERROR_SUCCESS;
        use windows::Win32::System::Registry::{
            HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, RegCloseKey, RegOpenKeyExW,
        };
        use windows::core::w;

        let mut hkey = HKEY::default();
        let rc = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                w!(r"SYSTEM\CurrentControlSet\Services\ViGEmBus"),
                Some(0),
                KEY_READ | KEY_WOW64_64KEY,
                &mut hkey,
            )
        };
        if rc == ERROR_SUCCESS {
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            true
        } else {
            false
        }
    }

    pub fn probe_vigembus_installed_win32() -> bool {
        // Verify live kernel bus end-state only (never report ready on a disabled/uninstalled
        // service whose registry key still lingers until reboot).
        vigem_client::Client::connect().is_ok()
    }

    enum VigemTarget {
        Xbox360 {
            target: vigem_client::Xbox360Wired<Arc<vigem_client::Client>>,
            rumble_tx: Arc<Mutex<mpsc::Sender<GamepadRumbleEvent>>>,
            notify_thread: Option<JoinHandle<()>>,
            last_report: QuantizedGamepadReport,
        },
        /// Note: `vigem-client v0.1.4` implements `DualShock4Wired::{new, plugin, wait_ready,
        /// update, unplug}` under `unstable_ds4` but does not yet expose DS4 rumble notification
        /// IOCTLs (`IOCTL_DS4_REQUEST_NOTIFICATION`). Full DS4 input reports (sticks with inverted
        /// Y, 8-way HAT, L2/R2 digital+analog, PS & Touchpad special buttons) are supported.
        DualShock4 {
            target: vigem_client::DualShock4Wired<Arc<vigem_client::Client>>,
            last_report: QuantizedGamepadReport,
        },
    }

    impl VigemTarget {
        fn kind(&self) -> GamepadKind {
            match self {
                Self::Xbox360 { .. } => GamepadKind::Xbox360,
                Self::DualShock4 { .. } => GamepadKind::DualShock4,
            }
        }

        fn update_rumble_tx(&self, tx: mpsc::Sender<GamepadRumbleEvent>) {
            if let Self::Xbox360 { rumble_tx, .. } = self
                && let Ok(mut guard) = rumble_tx.lock()
            {
                *guard = tx;
            }
        }

        fn update_state(&mut self, state: &GamepadState) {
            match self {
                Self::Xbox360 {
                    target,
                    last_report,
                    ..
                } => {
                    let mapped = to_x360_report(state);
                    if !last_report.update_x360(mapped) {
                        return;
                    }
                    let report: vigem_client::XGamepad = mapped.into();
                    if let Err(err) = target.update(&report) {
                        debug!("ViGEmBus Xbox360 slot {} update failed: {err}", state.slot);
                    }
                }
                Self::DualShock4 {
                    target,
                    last_report,
                } => {
                    let mapped = to_ds4_report(state);
                    if !last_report.update_ds4(mapped) {
                        return;
                    }
                    let report: vigem_client::DS4Report = mapped.into();
                    if let Err(err) = target.update(&report) {
                        debug!(
                            "ViGEmBus DualShock4 slot {} update failed: {err}",
                            state.slot
                        );
                    }
                }
            }
        }

        /// Sends a neutral zeroed report first, unplugs the virtual target, and joins any
        /// ViGEmBus notification thread so games never observe stuck buttons or axes.
        fn shutdown(self) {
            match self {
                Self::Xbox360 {
                    mut target,
                    notify_thread,
                    ..
                } => {
                    let _ = target.update(&vigem_client::XGamepad::default());
                    let _ = target.unplug();
                    drop(target);
                    if let Some(handle) = notify_thread {
                        let _ = handle.join();
                    }
                }
                Self::DualShock4 { mut target, .. } => {
                    let _ = target.update(&vigem_client::DS4Report::default());
                    let _ = target.unplug();
                    drop(target);
                }
            }
        }
    }

    #[derive(Default)]
    struct VigemState {
        client: Option<Arc<vigem_client::Client>>,
        slots: [Option<VigemTarget>; GAMEPAD_MAX_SLOTS as usize],
    }

    #[derive(Default)]
    struct VigemMailboxInner {
        queue: GamepadWorkerQueue,
        shutdown: bool,
    }

    struct VigemMailbox {
        inner: Mutex<VigemMailboxInner>,
        notify: Condvar,
    }

    /// Live Windows `ViGEmBus` virtual gamepad backend supporting up to 4 Xbox 360 / DualShock 4
    /// slots with lazy bus attachment, quantized report dedup, a dedicated non-Tokio OS worker
    /// thread for blocking `GetOverlappedResult` IOCTLs, and zero-leak teardown.
    pub struct VigemGamepadBackend {
        state: Arc<Mutex<VigemState>>,
        mailbox: Arc<VigemMailbox>,
        worker: Mutex<Option<JoinHandle<()>>>,
    }

    impl Default for VigemGamepadBackend {
        fn default() -> Self {
            Self::new()
        }
    }

    impl VigemGamepadBackend {
        pub fn new() -> Self {
            let state = Arc::new(Mutex::new(VigemState::default()));
            let mailbox = Arc::new(VigemMailbox {
                inner: Mutex::new(VigemMailboxInner::default()),
                notify: Condvar::new(),
            });
            let worker_state = Arc::clone(&state);
            let worker_mailbox = Arc::clone(&mailbox);
            let handle = std::thread::Builder::new()
                .name("vela-vigem-worker".to_string())
                .spawn(move || {
                    loop {
                        let next_state = {
                            let mut guard = worker_mailbox
                                .inner
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            loop {
                                if let Some(st) = guard.queue.pop_front() {
                                    break Some(st);
                                }
                                if guard.shutdown {
                                    break None;
                                }
                                guard = worker_mailbox
                                    .notify
                                    .wait(guard)
                                    .unwrap_or_else(|e| e.into_inner());
                            }
                        };
                        let Some(st) = next_state else {
                            break;
                        };
                        let mut guard = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(target) = guard.slots[st.slot as usize].as_mut() {
                            target.update_state(&st);
                        }
                    }
                })
                .ok();
            Self {
                state,
                mailbox,
                worker: Mutex::new(handle),
            }
        }

        fn ensure_client(&self) -> Result<Arc<vigem_client::Client>, vigem_client::Error> {
            {
                let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(ref client) = guard.client {
                    return Ok(Arc::clone(client));
                }
            }
            let connected = Arc::new(vigem_client::Client::connect()?);
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref existing) = guard.client {
                return Ok(Arc::clone(existing));
            }
            guard.client = Some(Arc::clone(&connected));
            Ok(connected)
        }

        fn drop_cached_client(&self) {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.slots.iter().all(Option::is_none) {
                guard.client = None;
            }
        }
    }

    impl GamepadBackend for VigemGamepadBackend {
        fn is_driver_installed(&self) -> bool {
            if let Ok(guard) = self.state.lock()
                && guard.client.is_some()
                && guard.slots.iter().any(Option::is_some)
            {
                return true;
            }
            probe_vigembus_installed_win32()
        }

        fn connect_slot(
            &self,
            slot: u8,
            kind: GamepadKind,
            rumble_tx: mpsc::Sender<GamepadRumbleEvent>,
        ) -> GamepadStatusSnapshot {
            if slot >= GAMEPAD_MAX_SLOTS {
                return GamepadStatusSnapshot {
                    slot,
                    connected: false,
                    driver_ready: self.is_driver_installed(),
                    kind,
                    message: format!("手柄槽位超出范围 (slot={slot}, max={GAMEPAD_MAX_SLOTS})"),
                };
            }
            let idx = slot as usize;

            // Reuse existing slot if the emulated controller kind matches; otherwise detach old first.
            let old_target = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(ref existing) = guard.slots[idx]
                    && existing.kind() == kind
                {
                    existing.update_rumble_tx(rumble_tx);
                    return GamepadStatusSnapshot {
                        slot,
                        connected: true,
                        driver_ready: true,
                        kind,
                        message: "ViGEmBus ready".to_string(),
                    };
                }
                guard.slots[idx].take()
            };
            if let Some(old) = old_target {
                old.shutdown();
            }

            let client = match self.ensure_client() {
                Ok(c) => c,
                Err(err) => {
                    let svc_registered = is_vigembus_service_registered();
                    warn!(
                        "ViGEmBus unavailable while attaching slot {slot}: {err} (service_registered={svc_registered})"
                    );
                    return GamepadStatusSnapshot {
                        slot,
                        connected: false,
                        driver_ready: false,
                        kind,
                        message: format_vigembus_unavailable_message(svc_registered).to_string(),
                    };
                }
            };

            let built = match kind {
                GamepadKind::Xbox360 => {
                    let mut target = vigem_client::Xbox360Wired::new(
                        Arc::clone(&client),
                        vigem_client::TargetId::XBOX360_WIRED,
                    );
                    if let Err(err) = target.plugin().and_then(|()| target.wait_ready()) {
                        warn!("ViGEmBus Xbox360 slot {slot} plugin failed: {err}");
                        self.drop_cached_client();
                        return GamepadStatusSnapshot {
                            slot,
                            connected: false,
                            driver_ready: false,
                            kind,
                            message: format!("无法挂载虚拟 Xbox 360 手柄: {err}"),
                        };
                    }
                    let shared_tx = Arc::new(Mutex::new(rumble_tx));
                    let notify_tx = Arc::clone(&shared_tx);
                    let notify_thread = match target.request_notification() {
                        Ok(reqn) => {
                            let mut throttle = RumbleThrottle::new();
                            Some(reqn.spawn_thread(move |_, notif| {
                                if let Some(ev) = throttle.filter(
                                    slot,
                                    notif.large_motor,
                                    notif.small_motor,
                                    Instant::now(),
                                ) && let Ok(tx) = notify_tx.lock()
                                {
                                    let _ = tx.try_send(ev);
                                }
                            }))
                        }
                        Err(err) => {
                            warn!(
                                "ViGEmBus Xbox360 slot {slot} rumble notification unavailable: {err}"
                            );
                            None
                        }
                    };
                    VigemTarget::Xbox360 {
                        target,
                        rumble_tx: shared_tx,
                        notify_thread,
                        last_report: QuantizedGamepadReport::None,
                    }
                }
                GamepadKind::DualShock4 => {
                    let mut target = vigem_client::DualShock4Wired::new(
                        Arc::clone(&client),
                        vigem_client::TargetId::DUALSHOCK4_WIRED,
                    );
                    if let Err(err) = target.plugin().and_then(|()| target.wait_ready()) {
                        warn!("ViGEmBus DualShock4 slot {slot} plugin failed: {err}");
                        self.drop_cached_client();
                        return GamepadStatusSnapshot {
                            slot,
                            connected: false,
                            driver_ready: false,
                            kind,
                            message: format!("无法挂载虚拟 DualShock 4 手柄: {err}"),
                        };
                    }
                    VigemTarget::DualShock4 {
                        target,
                        last_report: QuantizedGamepadReport::None,
                    }
                }
            };

            let displaced = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.slots[idx].replace(built)
            };
            if let Some(old) = displaced {
                old.shutdown();
            }

            info!(
                "Attached virtual {:?} gamepad on ViGEmBus slot {slot}",
                kind
            );
            GamepadStatusSnapshot {
                slot,
                connected: true,
                driver_ready: true,
                kind,
                message: "ViGEmBus ready".to_string(),
            }
        }

        fn disconnect_slot(&self, slot: u8) {
            if slot >= GAMEPAD_MAX_SLOTS {
                return;
            }
            {
                let mut m = self.mailbox.inner.lock().unwrap_or_else(|e| e.into_inner());
                m.queue.clear_slot(slot);
            }
            let removed = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let removed = guard.slots[slot as usize].take();
                if guard.slots.iter().all(Option::is_none) {
                    guard.client = None;
                }
                removed
            };
            if let Some(target) = removed {
                info!(
                    "Detaching virtual {:?} gamepad from ViGEmBus slot {slot}",
                    target.kind()
                );
                target.shutdown();
            }
        }

        fn update_state(&self, state: &GamepadState) {
            if state.slot >= GAMEPAD_MAX_SLOTS {
                return;
            }
            if self
                .worker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
            {
                let mut m = self.mailbox.inner.lock().unwrap_or_else(|e| e.into_inner());
                m.queue.enqueue(*state);
                drop(m);
                self.mailbox.notify.notify_one();
                return;
            }
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(target) = guard.slots[state.slot as usize].as_mut() {
                target.update_state(state);
            }
        }

        fn disconnect_all(&self) {
            {
                let mut m = self.mailbox.inner.lock().unwrap_or_else(|e| e.into_inner());
                m.queue.clear_all();
            }
            let drained: Vec<VigemTarget> = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.client = None;
                guard.slots.iter_mut().filter_map(Option::take).collect()
            };
            for target in drained {
                target.shutdown();
            }
        }
    }

    impl Drop for VigemGamepadBackend {
        fn drop(&mut self) {
            {
                let mut m = self.mailbox.inner.lock().unwrap_or_else(|e| e.into_inner());
                m.queue.clear_all();
                m.shutdown = true;
            }
            self.mailbox.notify.notify_one();
            if let Some(handle) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = handle.join();
            }
            self.disconnect_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x360_report_maps_all_buttons_excludes_touchpad_and_preserves_axis_signs() {
        let state = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_DPAD_UP
                | GAMEPAD_BTN_DPAD_RIGHT
                | GAMEPAD_BTN_START
                | GAMEPAD_BTN_BACK
                | GAMEPAD_BTN_LEFT_THUMB
                | GAMEPAD_BTN_RIGHT_THUMB
                | GAMEPAD_BTN_LEFT_SHOULDER
                | GAMEPAD_BTN_RIGHT_SHOULDER
                | GAMEPAD_BTN_GUIDE
                | GAMEPAD_BTN_TOUCHPAD
                | GAMEPAD_BTN_SOUTH
                | GAMEPAD_BTN_EAST
                | GAMEPAD_BTN_WEST
                | GAMEPAD_BTN_NORTH,
            lx: -1.0,
            ly: 1.0,
            rx: 1.0,
            ry: -1.0,
            lt: 200,
            rt: 255,
        };
        let rep = to_x360_report(&state);
        assert_eq!(
            rep.buttons,
            X360_BTN_DPAD_UP
                | X360_BTN_DPAD_RIGHT
                | X360_BTN_START
                | X360_BTN_BACK
                | X360_BTN_LEFT_THUMB
                | X360_BTN_RIGHT_THUMB
                | X360_BTN_LEFT_SHOULDER
                | X360_BTN_RIGHT_SHOULDER
                | X360_BTN_GUIDE
                | X360_BTN_A
                | X360_BTN_B
                | X360_BTN_X
                | X360_BTN_Y
        );
        // Bit 11 (TOUCHPAD) must NEVER leak into XInput buttons.
        assert_eq!(rep.buttons & GAMEPAD_BTN_TOUCHPAD, 0);
        assert_eq!(rep.thumb_lx, -32768);
        assert_eq!(rep.thumb_ly, 32767);
        assert_eq!(rep.thumb_rx, 32767);
        assert_eq!(rep.thumb_ry, -32768);
        assert_eq!(rep.left_trigger, 200);
        assert_eq!(rep.right_trigger, 255);

        // Non-finite axes sanitize safely to neutral 0.
        let dirty = GamepadState {
            lx: f32::NAN,
            ly: f32::INFINITY,
            rx: f32::NEG_INFINITY,
            ry: 0.0,
            ..Default::default()
        };
        let rep_dirty = to_x360_report(&dirty);
        assert_eq!(
            (
                rep_dirty.thumb_lx,
                rep_dirty.thumb_ly,
                rep_dirty.thumb_rx,
                rep_dirty.thumb_ry
            ),
            (0, 0, 0, 0)
        );
    }

    #[test]
    fn ds4_hat_maps_all_eight_directions_and_cancels_opposing_directions() {
        assert_eq!(map_dpad_to_ds4_hat(0), DS4_HAT_NONE);
        assert_eq!(map_dpad_to_ds4_hat(GAMEPAD_BTN_DPAD_UP), DS4_HAT_NORTH);
        assert_eq!(
            map_dpad_to_ds4_hat(GAMEPAD_BTN_DPAD_UP | GAMEPAD_BTN_DPAD_RIGHT),
            DS4_HAT_NORTHEAST
        );
        assert_eq!(map_dpad_to_ds4_hat(GAMEPAD_BTN_DPAD_RIGHT), DS4_HAT_EAST);
        assert_eq!(
            map_dpad_to_ds4_hat(GAMEPAD_BTN_DPAD_DOWN | GAMEPAD_BTN_DPAD_RIGHT),
            DS4_HAT_SOUTHEAST
        );
        assert_eq!(map_dpad_to_ds4_hat(GAMEPAD_BTN_DPAD_DOWN), DS4_HAT_SOUTH);
        assert_eq!(
            map_dpad_to_ds4_hat(GAMEPAD_BTN_DPAD_DOWN | GAMEPAD_BTN_DPAD_LEFT),
            DS4_HAT_SOUTHWEST
        );
        assert_eq!(map_dpad_to_ds4_hat(GAMEPAD_BTN_DPAD_LEFT), DS4_HAT_WEST);
        assert_eq!(
            map_dpad_to_ds4_hat(GAMEPAD_BTN_DPAD_UP | GAMEPAD_BTN_DPAD_LEFT),
            DS4_HAT_NORTHWEST
        );

        // Opposing directions cancel cleanly -> None (8).
        assert_eq!(
            map_dpad_to_ds4_hat(GAMEPAD_BTN_DPAD_UP | GAMEPAD_BTN_DPAD_DOWN),
            DS4_HAT_NONE
        );
        assert_eq!(
            map_dpad_to_ds4_hat(GAMEPAD_BTN_DPAD_LEFT | GAMEPAD_BTN_DPAD_RIGHT),
            DS4_HAT_NONE
        );
        assert_eq!(
            map_dpad_to_ds4_hat(
                GAMEPAD_BTN_DPAD_UP
                    | GAMEPAD_BTN_DPAD_DOWN
                    | GAMEPAD_BTN_DPAD_LEFT
                    | GAMEPAD_BTN_DPAD_RIGHT
            ),
            DS4_HAT_NONE
        );
    }

    #[test]
    fn ds4_report_maps_inverted_y_face_buttons_triggers_and_special_buttons() {
        let neutral = to_ds4_report(&GamepadState::default());
        assert_eq!(neutral, Ds4MappedReport::default());
        assert_eq!(
            (
                neutral.thumb_lx,
                neutral.thumb_ly,
                neutral.thumb_rx,
                neutral.thumb_ry
            ),
            (128, 128, 128, 128)
        );
        assert_eq!(neutral.buttons, DS4_HAT_NONE);
        assert_eq!(neutral.special, 0);

        // Full UP (+1.0) on DS4 Y MUST map to 0; full DOWN (-1.0) MUST map to 255!
        let state = GamepadState {
            slot: 1,
            buttons: GAMEPAD_BTN_SOUTH
                | GAMEPAD_BTN_EAST
                | GAMEPAD_BTN_WEST
                | GAMEPAD_BTN_NORTH
                | GAMEPAD_BTN_DPAD_UP
                | GAMEPAD_BTN_DPAD_LEFT
                | GAMEPAD_BTN_LEFT_SHOULDER
                | GAMEPAD_BTN_RIGHT_SHOULDER
                | GAMEPAD_BTN_BACK
                | GAMEPAD_BTN_START
                | GAMEPAD_BTN_LEFT_THUMB
                | GAMEPAD_BTN_RIGHT_THUMB
                | GAMEPAD_BTN_GUIDE
                | GAMEPAD_BTN_TOUCHPAD,
            lx: -1.0,
            ly: 1.0,  // UP -> 0
            rx: 1.0,  // RIGHT -> 255
            ry: -1.0, // DOWN -> 255
            lt: 13,   // > 12 -> L2 digital asserted
            rt: 12,   // == 12 -> R2 digital NOT asserted
        };
        let rep = to_ds4_report(&state);
        assert_eq!(rep.thumb_lx, 0);
        assert_eq!(rep.thumb_ly, 0);
        assert_eq!(rep.thumb_rx, 255);
        assert_eq!(rep.thumb_ry, 255);
        assert_eq!(rep.buttons & 0x000F, DS4_HAT_NORTHWEST);
        assert_eq!(
            rep.buttons & !0x000F,
            DS4_BTN_SQUARE
                | DS4_BTN_CROSS
                | DS4_BTN_CIRCLE
                | DS4_BTN_TRIANGLE
                | DS4_BTN_SHOULDER_LEFT
                | DS4_BTN_SHOULDER_RIGHT
                | DS4_BTN_TRIGGER_LEFT
                | DS4_BTN_SHARE
                | DS4_BTN_OPTIONS
                | DS4_BTN_THUMB_LEFT
                | DS4_BTN_THUMB_RIGHT
        );
        assert_eq!(rep.buttons & DS4_BTN_TRIGGER_RIGHT, 0);
        assert_eq!(rep.special, DS4_SPECIAL_PS | DS4_SPECIAL_TOUCHPAD);
        assert_eq!(rep.trigger_l, 13);
        assert_eq!(rep.trigger_r, 12);
    }

    #[test]
    fn rumble_throttle_enforces_30hz_200ms_dedup_and_immediate_zero_stop() {
        let mut throttle = RumbleThrottle::new();
        let t0 = Instant::now();

        // First non-zero emits immediately with 300ms duration.
        assert_eq!(
            throttle.filter(0, 180, 64, t0),
            Some(GamepadRumbleEvent {
                slot: 0,
                large_motor: 180,
                small_motor: 64,
                duration_ms: 300,
            })
        );

        // Identical motor pair within 200ms is deduped.
        assert_eq!(
            throttle.filter(0, 180, 64, t0 + Duration::from_millis(50)),
            None
        );
        assert_eq!(
            throttle.filter(0, 180, 64, t0 + Duration::from_millis(199)),
            None
        );

        // Distinct non-zero pair within 33ms is throttled (max 30Hz).
        assert_eq!(
            throttle.filter(0, 220, 100, t0 + Duration::from_millis(20)),
            None
        );
        // Distinct non-zero pair at >= 33ms passes through.
        let t1 = t0 + Duration::from_millis(33);
        assert_eq!(
            throttle.filter(0, 220, 100, t1),
            Some(GamepadRumbleEvent {
                slot: 0,
                large_motor: 220,
                small_motor: 100,
                duration_ms: 300,
            })
        );

        // Zero stop ALWAYS passes immediately (even 1ms after a non-zero emit!).
        let t2 = t1 + Duration::from_millis(1);
        assert_eq!(
            throttle.filter(0, 0, 0, t2),
            Some(GamepadRumbleEvent {
                slot: 0,
                large_motor: 0,
                small_motor: 0,
                duration_ms: 0,
            })
        );

        // Identical non-zero keepalive re-emits after >= 200ms.
        let t3 = t2 + Duration::from_millis(40);
        assert!(throttle.filter(0, 150, 50, t3).is_some());
        assert_eq!(
            throttle.filter(0, 150, 50, t3 + Duration::from_millis(200)),
            Some(GamepadRumbleEvent {
                slot: 0,
                large_motor: 150,
                small_motor: 50,
                duration_ms: 300,
            })
        );
    }

    #[test]
    fn simulated_backend_and_manager_handle_missing_driver_kind_switch_and_cleanup() {
        let missing_mgr =
            GamepadManager::with_backend(Arc::new(SimulatedGamepadBackend::new(false)));
        assert!(!missing_mgr.is_driver_installed());
        let (tx, _rx) = mpsc::channel(8);
        let status = missing_mgr.connect_slot(0, GamepadKind::Xbox360, "Pad".into(), tx);
        assert!(!status.connected);
        assert!(!status.driver_ready);
        assert_eq!(status.message, VIGEMBUS_MISSING_MESSAGE);
        assert!(missing_mgr.active_gamepads().is_empty());

        let sim = Arc::new(SimulatedGamepadBackend::new(true));
        let mgr = GamepadManager::with_backend(Arc::clone(&sim) as Arc<dyn GamepadBackend>);
        let (tx1, mut rx1) = mpsc::channel(8);
        let st1 = mgr.connect_slot(0, GamepadKind::Xbox360, "Xbox Pad".into(), tx1.clone());
        assert!(st1.connected && st1.driver_ready);
        assert_eq!(mgr.active_gamepads().len(), 1);
        assert_eq!(mgr.active_gamepads()[0].kind, GamepadKind::Xbox360);

        // Switching slot 0 from Xbox360 -> DualShock4 zeroes & unplugs old target first.
        let st2 = mgr.connect_slot(0, GamepadKind::DualShock4, "DualSense".into(), tx1);
        assert!(st2.connected && st2.kind == GamepadKind::DualShock4);
        assert_eq!(sim.zeroed_disconnects(), vec![(0, GamepadKind::Xbox360)]);

        // Inject synthetic rumble -> delivered non-blockingly over bounded channel.
        let now = Instant::now();
        assert!(sim.inject_rumble(0, 200, 80, now).is_some());
        let ev = rx1.try_recv().expect("rumble event received");
        assert_eq!(
            ev,
            GamepadRumbleEvent {
                slot: 0,
                large_motor: 200,
                small_motor: 80,
                duration_ms: 300,
            }
        );

        // Disconnect-all clears all active slots and emits neutral report first.
        mgr.disconnect_all();
        assert!(mgr.active_gamepads().is_empty());
        assert_eq!(sim.disconnect_all_calls(), 1);
        assert_eq!(
            sim.zeroed_disconnects(),
            vec![(0, GamepadKind::Xbox360), (0, GamepadKind::DualShock4)]
        );
    }

    #[test]
    fn rumble_throttle_suppresses_initial_and_consecutive_idle_zero_stops() {
        let mut throttle = RumbleThrottle::new();
        let t0 = Instant::now();

        // 1. Initial idle `(0, 0)` notifications before any vibration (e.g. 60Hz idle polling)
        //    must be suppressed so Stream 0 is never flooded.
        for i in 0..60u64 {
            assert_eq!(
                throttle.filter(0, 0, 0, t0 + Duration::from_millis(i * 16)),
                None,
                "initial idle zero sample {i} must be suppressed"
            );
        }

        // 2. First non-zero pulse right after suppressed idle zeros emits immediately (not
        //    artificially delayed by the 33ms rate limit).
        let t_on = t0 + Duration::from_millis(60 * 16 + 2);
        assert_eq!(
            throttle.filter(0, 180, 90, t_on),
            Some(GamepadRumbleEvent {
                slot: 0,
                large_motor: 180,
                small_motor: 90,
                duration_ms: 300,
            })
        );

        // 3. First non-zero -> `(0, 0)` transition passes immediately (1ms latency) with duration 0.
        let t_off = t_on + Duration::from_millis(1);
        assert_eq!(
            throttle.filter(0, 0, 0, t_off),
            Some(GamepadRumbleEvent {
                slot: 0,
                large_motor: 0,
                small_motor: 0,
                duration_ms: 0,
            })
        );

        // 4. Subsequent consecutive `(0, 0)` samples at 60Hz across 2 full seconds (well beyond
        //    the 200ms dedup window) are ALL suppressed.
        for i in 1..=120u64 {
            assert_eq!(
                throttle.filter(0, 0, 0, t_off + Duration::from_millis(i * 16)),
                None,
                "consecutive idle zero sample {i} after stop must be suppressed"
            );
        }

        // 5. A new non-zero pulse followed by `(0, 0)` emits the stop once immediately again.
        let t_on2 = t_off + Duration::from_millis(2_000);
        assert!(throttle.filter(0, 0, 200, t_on2).is_some());
        assert_eq!(
            throttle.filter(0, 0, 0, t_on2 + Duration::from_millis(2)),
            Some(GamepadRumbleEvent {
                slot: 0,
                large_motor: 0,
                small_motor: 0,
                duration_ms: 0,
            })
        );
        assert_eq!(
            throttle.filter(0, 0, 0, t_on2 + Duration::from_millis(18)),
            None
        );
    }

    #[test]
    fn gamepad_manager_reset_all_neutral_zeroes_connected_slots_without_unplugging() {
        let sim = Arc::new(SimulatedGamepadBackend::new(true));
        let mgr = GamepadManager::with_backend(Arc::clone(&sim) as Arc<dyn GamepadBackend>);
        let (tx, _rx) = mpsc::channel(8);

        assert!(
            mgr.connect_slot(0, GamepadKind::Xbox360, "Xbox Pad".into(), tx.clone())
                .connected
        );
        assert!(
            mgr.connect_slot(2, GamepadKind::DualShock4, "DualSense".into(), tx)
                .connected
        );

        let held_0 = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH | GAMEPAD_BTN_RIGHT_SHOULDER,
            lx: 0.75,
            ly: -0.5,
            rx: -1.0,
            ry: 1.0,
            lt: 180,
            rt: 255,
        };
        let held_2 = GamepadState {
            slot: 2,
            buttons: GAMEPAD_BTN_WEST | GAMEPAD_BTN_TOUCHPAD,
            lx: -0.25,
            ly: 1.0,
            rx: 0.5,
            ry: -0.5,
            lt: 255,
            rt: 64,
        };
        mgr.update_state(&held_0);
        mgr.update_state(&held_2);
        assert_eq!(sim.applied_states(), vec![held_0, held_2]);

        // Zero all connected slots without detaching/unplugging them.
        mgr.reset_all_neutral();

        let neutral_0 = GamepadState {
            slot: 0,
            ..Default::default()
        };
        let neutral_2 = GamepadState {
            slot: 2,
            ..Default::default()
        };
        assert_eq!(
            sim.applied_states(),
            vec![held_0, held_2, neutral_0, neutral_2]
        );
        assert_eq!(
            sim.connected_slots(),
            vec![(0, GamepadKind::Xbox360), (2, GamepadKind::DualShock4)]
        );
        assert_eq!(mgr.active_gamepads().len(), 2);
        assert!(sim.zeroed_disconnects().is_empty());
        assert_eq!(sim.disconnect_all_calls(), 0);

        // Slots remain usable after neutral reset without re-attaching.
        let resumed_0 = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_NORTH,
            ..Default::default()
        };
        mgr.update_state(&resumed_0);
        assert_eq!(sim.applied_states().last(), Some(&resumed_0));
    }

    #[test]
    fn vigembus_unavailable_message_distinguishes_missing_vs_inactive_service() {
        assert_eq!(
            format_vigembus_unavailable_message(false),
            VIGEMBUS_MISSING_MESSAGE
        );
        assert_eq!(
            format_vigembus_unavailable_message(true),
            VIGEMBUS_INACTIVE_MESSAGE
        );
        assert_ne!(VIGEMBUS_MISSING_MESSAGE, VIGEMBUS_INACTIVE_MESSAGE);
    }

    #[test]
    fn gamepad_worker_queue_coalesces_steady_analog_and_preserves_discrete_edges() {
        let mut q = GamepadWorkerQueue::default();

        // 1. First state (button press) is always an edge.
        let s1 = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH,
            lx: 0.2,
            ..Default::default()
        };
        q.enqueue(s1);
        // 2. 20 steady-analog drags with same buttons coalesce into 1 single latest analog item!
        for i in 1..=20 {
            q.enqueue(GamepadState {
                slot: 0,
                buttons: GAMEPAD_BTN_SOUTH,
                lx: 0.2 + (i as f32) * 0.03,
                ..Default::default()
            });
        }
        assert_eq!(
            q.len(),
            2,
            "20 steady drags must coalesce into 1 item after edge"
        );

        // 3. Return-to-zero on lx is preserved as a discrete edge (not coalesced away).
        let zero_lx = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH,
            lx: 0.0,
            ..Default::default()
        };
        q.enqueue(zero_lx);

        // 4. Button release is preserved as a discrete edge.
        let rel = GamepadState {
            slot: 0,
            buttons: 0,
            lx: 0.0,
            ..Default::default()
        };
        q.enqueue(rel);

        assert_eq!(q.pop_front(), Some(s1));
        let coalesced_drag = q.pop_front().unwrap();
        assert!((coalesced_drag.lx - 0.8).abs() < 1e-5);
        assert_eq!(q.pop_front(), Some(zero_lx));
        assert_eq!(q.pop_front(), Some(rel));
        assert_eq!(q.pop_front(), None);
    }

    #[test]
    fn quantized_gamepad_report_deduplicates_identical_sub_lsb_updates() {
        let mut x360 = QuantizedGamepadReport::None;
        let base = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH,
            lx: 0.5,
            ly: -0.25,
            rt: 128,
            ..Default::default()
        };
        let sub_lsb = GamepadState {
            lx: 0.5 + 1e-6,
            ..base
        };
        let distinct = GamepadState { lx: 0.51, ..base };
        assert!(x360.update_x360(to_x360_report(&base)));
        assert!(
            !x360.update_x360(to_x360_report(&sub_lsb)),
            "identical quantized Xbox360 report must be deduplicated"
        );
        assert!(x360.update_x360(to_x360_report(&distinct)));

        let mut ds4 = QuantizedGamepadReport::None;
        assert!(ds4.update_ds4(to_ds4_report(&base)));
        assert!(
            !ds4.update_ds4(to_ds4_report(&sub_lsb)),
            "identical quantized DS4 report must be deduplicated"
        );
        assert!(ds4.update_ds4(to_ds4_report(&distinct)));
    }
}
