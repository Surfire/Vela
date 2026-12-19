//! Windows lock-screen & secure-desktop detector, SYSTEM thread desktop switcher,
//! and dynamic `sas.dll` (`SendSAS`) remote Ctrl+Alt+Del unlock helper.
//!
//! Pure-Rust classification, SAS chord matching, and state-transition deduplication
//! compile and run unit tests on all platforms; Win32 calls are gated under `#[cfg(windows)]`.

use crate::keymap::mac_modifiers;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use vela_protocol::DesktopStateKind;

/// Default background poll interval for `LockStateMonitor` (low CPU, zero GPU/hot-path cost).
pub const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(350);

/// macOS ANSI keycode for Forward Delete (`Fn+Delete` / PC `Delete`).
pub const MAC_KEYCODE_FORWARD_DELETE: u16 = 117;

/// macOS ANSI keycode for Backspace (`Delete` on Mac keyboards).
pub const MAC_KEYCODE_BACKSPACE: u16 = 51;

/// Explicit five-state Windows desktop classification.
///
/// Invariants (D1/D2):
/// - NEVER infer `SecurePrompt` (UAC) solely from the `"Winlogon"` desktop name.
/// - NEVER infer `Locked` solely from `OpenInputDesktop` returning `ERROR_ACCESS_DENIED`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopState {
    #[default]
    Interactive,
    Locked,
    SecurePrompt,
    AccessDenied,
    Transitioning,
}

impl DesktopState {
    pub const fn to_wire(self) -> DesktopStateKind {
        match self {
            Self::Interactive => DesktopStateKind::Interactive,
            Self::Locked => DesktopStateKind::Locked,
            Self::SecurePrompt => DesktopStateKind::SecurePrompt,
            Self::AccessDenied => DesktopStateKind::AccessDenied,
            Self::Transitioning => DesktopStateKind::Transitioning,
        }
    }

    pub const fn is_interactive(self) -> bool {
        matches!(self, Self::Interactive)
    }

    pub const fn is_isolated(self) -> bool {
        !self.is_interactive()
    }
}

/// Point-in-time snapshot of the active Windows desktop and session lock state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockStateSnapshot {
    /// Explicit five-state desktop classification.
    #[serde(default)]
    pub state: DesktopState,
    /// True when the active Windows session is confirmed locked (or screen saver active).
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
            state: DesktopState::Interactive,
            locked: false,
            secure_desktop: false,
            desktop_name: "Default".to_string(),
            service_unlock_available: false,
            suggested_username: String::new(),
        }
    }
}

impl LockStateSnapshot {
    /// Derives the authoritative 5-state classification, tolerating callers that construct a
    /// legacy snapshot with `locked: true` and default `state`.
    pub fn effective_state(&self) -> DesktopState {
        if self.state != DesktopState::Interactive {
            return self.state;
        }
        if self.locked {
            DesktopState::Locked
        } else if self.secure_desktop {
            DesktopState::SecurePrompt
        } else {
            DesktopState::Interactive
        }
    }
}

/// Classifies a Win32 desktop name returned by `GetUserObjectInformationW(..., UOI_NAME, ...)`
/// into `(locked, secure_desktop)`.
///
/// - `"Winlogon"` -> `(true, true)` (secure desktop; callers MUST combine with WTS lock & UAC
///   process evidence before deciding between `Locked`, `SecurePrompt`, and `Transitioning`)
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

/// Combines Win32 desktop-name inspection, `OpenInputDesktop` access-denied hints, WTS
/// `WTSSessionInfoEx` lock flags, and optional UAC consent-UI process confirmation into a
/// normalized five-state [`LockStateSnapshot`].
///
/// Strict classification invariants:
/// 1. `"Winlogon"` alone NEVER classifies as `SecurePrompt` (UAC): requires `wts_session_locked ==
///    Some(false)` AND `consent_ui_active == Some(true)`. Otherwise `"Winlogon"` + `Some(true)` ->
///    `Locked`, and ambiguous `"Winlogon"` -> `Transitioning`.
/// 2. `open_input_desktop_denied == true` NEVER implies `Locked` on its own: without explicit
///    `wts_session_locked == Some(true)`, classifies strictly as `AccessDenied` (`locked = false`).
pub fn resolve_lock_state_v2(
    desktop_name: Option<&str>,
    open_input_desktop_denied: bool,
    wts_session_locked: Option<bool>,
    consent_ui_active: Option<bool>,
    service_unlock_available: bool,
    suggested_username: String,
) -> LockStateSnapshot {
    let clean_user = suggested_username.trim().to_string();

    if let Some(raw_name) = desktop_name {
        let trimmed = raw_name.trim();
        if trimmed.is_empty() {
            return LockStateSnapshot {
                state: DesktopState::Transitioning,
                locked: false,
                secure_desktop: false,
                desktop_name: "Unknown".to_string(),
                service_unlock_available,
                suggested_username: clean_user,
            };
        }
        let name = trimmed.to_string();
        if is_winlogon_desktop_name(&name) {
            return match (wts_session_locked, consent_ui_active) {
                (Some(true), _) => LockStateSnapshot {
                    state: DesktopState::Locked,
                    locked: true,
                    secure_desktop: true,
                    desktop_name: name,
                    service_unlock_available,
                    suggested_username: clean_user,
                },
                (Some(false), Some(true)) => LockStateSnapshot {
                    state: DesktopState::SecurePrompt,
                    locked: false,
                    secure_desktop: true,
                    desktop_name: name,
                    service_unlock_available,
                    suggested_username: clean_user,
                },
                _ => LockStateSnapshot {
                    state: DesktopState::Transitioning,
                    locked: false,
                    secure_desktop: true,
                    desktop_name: name,
                    service_unlock_available,
                    suggested_username: clean_user,
                },
            };
        }
        let (desk_locked, _) = classify_desktop_name(&name);
        if desk_locked {
            return LockStateSnapshot {
                state: DesktopState::Locked,
                locked: true,
                secure_desktop: false,
                desktop_name: name,
                service_unlock_available,
                suggested_username: clean_user,
            };
        }
        if wts_session_locked == Some(true) {
            return LockStateSnapshot {
                state: DesktopState::Transitioning,
                locked: true,
                secure_desktop: false,
                desktop_name: name,
                service_unlock_available,
                suggested_username: clean_user,
            };
        }
        return LockStateSnapshot {
            state: DesktopState::Interactive,
            locked: false,
            secure_desktop: false,
            desktop_name: name,
            service_unlock_available,
            suggested_username: clean_user,
        };
    }

    if wts_session_locked == Some(true) {
        return LockStateSnapshot {
            state: DesktopState::Locked,
            locked: true,
            secure_desktop: open_input_desktop_denied,
            desktop_name: "Winlogon".to_string(),
            service_unlock_available,
            suggested_username: clean_user,
        };
    }

    if open_input_desktop_denied {
        return LockStateSnapshot {
            state: DesktopState::AccessDenied,
            locked: false,
            secure_desktop: false,
            desktop_name: "AccessDenied".to_string(),
            service_unlock_available,
            suggested_username: clean_user,
        };
    }

    LockStateSnapshot {
        state: DesktopState::Transitioning,
        locked: false,
        secure_desktop: false,
        desktop_name: "Unknown".to_string(),
        service_unlock_available,
        suggested_username: clean_user,
    }
}

/// Convenience wrapper around [`resolve_lock_state_v2`] when no separate UAC consent-UI process
/// probe is supplied (`consent_ui_active = None`).
pub fn resolve_lock_state(
    desktop_name: Option<&str>,
    open_input_desktop_denied: bool,
    wts_session_locked: Option<bool>,
    service_unlock_available: bool,
    suggested_username: String,
) -> LockStateSnapshot {
    resolve_lock_state_v2(
        desktop_name,
        open_input_desktop_denied,
        wts_session_locked,
        None,
        service_unlock_available,
        suggested_username,
    )
}

/// Real desktop capabilities owned by the session agent process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopCapabilities {
    pub running_as_system: bool,
    pub can_switch_desktop: bool,
    pub can_capture_secure_desktop: bool,
    pub can_send_sas: bool,
}

impl DesktopCapabilities {
    pub const fn from_system_privilege(running_as_system: bool) -> Self {
        Self {
            running_as_system,
            can_switch_desktop: running_as_system,
            can_capture_secure_desktop: running_as_system,
            can_send_sas: running_as_system,
        }
    }
}

/// Point-in-time read-only view of [`DesktopCoordinator`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopCoordinatorSnapshot {
    pub session_id: u32,
    pub desktop_epoch: u64,
    pub state: DesktopState,
    pub capabilities: DesktopCapabilities,
    pub desktop_name: String,
    pub suggested_username: String,
    pub awaiting_interactive_keyframe: bool,
}

/// Explicit transition actions emitted by [`DesktopCoordinator::on_state_change`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopTransitionAction {
    pub changed: bool,
    pub prev_state: DesktopState,
    pub next_state: DesktopState,
    pub desktop_epoch: u64,
    pub release_held_inputs: bool,
    pub cancel_unlock_typing: bool,
    pub rebuild_interactive_capture: bool,
    pub input_frozen: bool,
}

struct DesktopCoordinatorInner {
    state: DesktopState,
    capabilities: DesktopCapabilities,
    desktop_name: String,
    suggested_username: String,
    awaiting_interactive_keyframe: bool,
    interactive_keyframe_epoch: Option<u64>,
}

/// Agent-owned single source of truth coordinating Windows desktop transitions, epoch fencing,
/// input/capture/output freeze, and post-unlock real-keyframe resumption.
pub struct DesktopCoordinator {
    session_id: u32,
    desktop_epoch: Arc<AtomicU64>,
    inner: RwLock<DesktopCoordinatorInner>,
}

impl DesktopCoordinator {
    pub fn new(
        session_id: u32,
        initial: &LockStateSnapshot,
        capabilities: DesktopCapabilities,
    ) -> Self {
        let initial_state = initial.effective_state();
        Self {
            session_id,
            desktop_epoch: Arc::new(AtomicU64::new(1)),
            inner: RwLock::new(DesktopCoordinatorInner {
                state: initial_state,
                capabilities,
                desktop_name: initial.desktop_name.clone(),
                suggested_username: initial.suggested_username.clone(),
                awaiting_interactive_keyframe: false,
                interactive_keyframe_epoch: if initial_state.is_interactive() {
                    Some(1)
                } else {
                    None
                },
            }),
        }
    }

    pub fn session_id(&self) -> u32 {
        self.session_id
    }

    pub fn epoch(&self) -> u64 {
        self.desktop_epoch.load(Ordering::Acquire)
    }

    /// Shared lock-free epoch handle for worker threads (`Win32InputWorker`, capture/cursor pumps)
    /// to drop stale-epoch work without taking any lock on the hot path.
    pub fn epoch_handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.desktop_epoch)
    }

    pub fn state(&self) -> DesktopState {
        self.inner
            .read()
            .map(|g| g.state)
            .unwrap_or(DesktopState::Transitioning)
    }

    pub fn capabilities(&self) -> DesktopCapabilities {
        self.inner
            .read()
            .map(|g| g.capabilities)
            .unwrap_or_default()
    }

    pub fn awaiting_interactive_keyframe(&self) -> bool {
        self.inner
            .read()
            .map(|g| g.awaiting_interactive_keyframe)
            .unwrap_or(true)
    }

    pub fn snapshot(&self) -> DesktopCoordinatorSnapshot {
        let epoch = self.epoch();
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        DesktopCoordinatorSnapshot {
            session_id: self.session_id,
            desktop_epoch: epoch,
            state: g.state,
            capabilities: g.capabilities,
            desktop_name: g.desktop_name.clone(),
            suggested_username: g.suggested_username.clone(),
            awaiting_interactive_keyframe: g.awaiting_interactive_keyframe,
        }
    }

    /// Applies an observed [`LockStateSnapshot`]. Any change in [`DesktopState`] atomically
    /// increments `desktop_epoch`, freezes normal outputs/inputs, requests release of held inputs,
    /// and (when returning to `Interactive`) requires a real new keyframe before unfreezing input.
    pub fn on_state_change(&self, next: &LockStateSnapshot) -> DesktopTransitionAction {
        let next_state = next.effective_state();
        let mut g = self.inner.write().unwrap_or_else(|e| e.into_inner());
        g.desktop_name = next.desktop_name.clone();
        g.suggested_username = next.suggested_username.clone();
        if next.service_unlock_available && !g.capabilities.running_as_system {
            g.capabilities = DesktopCapabilities::from_system_privilege(true);
        }

        let prev_state = g.state;
        if prev_state == next_state {
            let epoch = self.desktop_epoch.load(Ordering::Acquire);
            return DesktopTransitionAction {
                changed: false,
                prev_state,
                next_state,
                desktop_epoch: epoch,
                release_held_inputs: false,
                cancel_unlock_typing: false,
                rebuild_interactive_capture: false,
                input_frozen: !next_state.is_interactive() || g.awaiting_interactive_keyframe,
            };
        }

        let new_epoch = self.desktop_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        g.state = next_state;
        let returning_to_interactive = next_state.is_interactive() && !prev_state.is_interactive();
        g.awaiting_interactive_keyframe = returning_to_interactive;
        if !next_state.is_interactive() {
            g.interactive_keyframe_epoch = None;
        }

        DesktopTransitionAction {
            changed: true,
            prev_state,
            next_state,
            desktop_epoch: new_epoch,
            release_held_inputs: next_state.is_isolated(),
            cancel_unlock_typing: next_state != DesktopState::Locked,
            rebuild_interactive_capture: returning_to_interactive,
            input_frozen: !next_state.is_interactive() || g.awaiting_interactive_keyframe,
        }
    }

    /// Marks that a real keyframe belonging to `frame_epoch` has been produced on the rebuilt
    /// interactive desktop capture pipeline, unfreezing ordinary input & cursor publishing.
    pub fn mark_interactive_keyframe_delivered(&self, frame_epoch: u64) -> bool {
        let mut g = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let cur_epoch = self.desktop_epoch.load(Ordering::Acquire);
        if frame_epoch != cur_epoch
            || g.state != DesktopState::Interactive
            || !g.awaiting_interactive_keyframe
        {
            return false;
        }
        g.awaiting_interactive_keyframe = false;
        g.interactive_keyframe_epoch = Some(frame_epoch);
        true
    }

    /// True strictly when ordinary pointer/keyboard/scroll/space/zoom/gamepad input is permitted.
    pub fn allows_normal_input(&self) -> bool {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        g.state == DesktopState::Interactive && !g.awaiting_interactive_keyframe
    }

    /// True strictly when Winlogon credential typing is permitted (`Locked` + `LocalSystem`).
    pub fn allows_winlogon_unlock_input(&self) -> bool {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        g.state == DesktopState::Locked && g.capabilities.can_send_sas
    }

    /// True strictly when an explicit user-initiated SAS (`Ctrl+Alt+Del`) chord may invoke `SendSAS`.
    pub fn allows_sas_chord(&self) -> bool {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        g.capabilities.can_send_sas
            && matches!(g.state, DesktopState::Locked | DesktopState::Interactive)
    }

    /// True when normal interactive video capture/emission is active.
    pub fn allows_normal_video(&self) -> bool {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        g.state == DesktopState::Interactive
    }

    /// Pre-send epoch verification for normal video frames (discards stale-epoch frames).
    pub fn can_publish_video(&self, frame_epoch: u64) -> bool {
        let cur = self.desktop_epoch.load(Ordering::Acquire);
        if cur != frame_epoch {
            return false;
        }
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        g.state == DesktopState::Interactive
            && self.desktop_epoch.load(Ordering::Acquire) == frame_epoch
    }

    /// Pre-send epoch verification for privileged Winlogon/SecurePrompt GDI still frames.
    pub fn can_publish_lock_still(&self, frame_epoch: u64) -> bool {
        let cur = self.desktop_epoch.load(Ordering::Acquire);
        if cur != frame_epoch {
            return false;
        }
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        g.capabilities.can_capture_secure_desktop
            && matches!(g.state, DesktopState::Locked | DesktopState::SecurePrompt)
            && self.desktop_epoch.load(Ordering::Acquire) == frame_epoch
    }

    /// True when on-demand snapshot capture is allowed (strictly interactive + unfrozen).
    pub fn allows_snapshot(&self) -> bool {
        self.allows_normal_input()
    }

    /// Pre-send epoch verification for on-demand snapshots.
    pub fn can_publish_snapshot(&self, captured_epoch: u64) -> bool {
        self.desktop_epoch.load(Ordering::Acquire) == captured_epoch && self.allows_snapshot()
    }

    /// True when display/window thumbnail capture is allowed (strictly interactive + unfrozen).
    pub fn allows_thumbnails(&self) -> bool {
        self.allows_normal_input()
    }

    /// Pre-send epoch verification for window/display thumbnails.
    pub fn can_publish_thumbnails(&self, captured_epoch: u64) -> bool {
        self.desktop_epoch.load(Ordering::Acquire) == captured_epoch && self.allows_thumbnails()
    }

    /// True when live cursor updates may be published.
    pub fn allows_cursor(&self) -> bool {
        self.allows_normal_input()
    }

    /// Pre-send epoch verification for cursor updates.
    pub fn can_publish_cursor(&self, captured_epoch: u64) -> bool {
        self.desktop_epoch.load(Ordering::Acquire) == captured_epoch && self.allows_cursor()
    }

    /// Builds the trailing `ControlMessage::DesktopStateV2` (`61`) payload for negotiated peers.
    pub fn to_desktop_state_v2(&self) -> vela_protocol::ControlMessage {
        let snap = self.snapshot();
        vela_protocol::ControlMessage::DesktopStateV2 {
            session_id: snap.session_id,
            desktop_epoch: snap.desktop_epoch,
            state: snap.state.to_wire(),
            desktop_name: snap.desktop_name,
            can_capture_secure_desktop: snap.capabilities.can_capture_secure_desktop,
            can_send_sas: snap.capabilities.can_send_sas,
            input_frozen: !self.allows_normal_input(),
            suggested_username: snap.suggested_username,
        }
    }
}

/// Explicit failure reason returned when thread desktop switching fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopSwitchError {
    AccessDenied,
    PolicyMismatch { active: String },
    OpenFailed(String),
    SetThreadDesktopFailed(String),
    UnsupportedPlatform,
}

impl fmt::Display for DesktopSwitchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AccessDenied => write!(f, "OpenInputDesktop access denied"),
            Self::PolicyMismatch { active } => {
                write!(f, "active desktop '{active}' rejected by switch policy")
            }
            Self::OpenFailed(detail) => write!(f, "OpenInputDesktop failed: {detail}"),
            Self::SetThreadDesktopFailed(detail) => write!(f, "SetThreadDesktop failed: {detail}"),
            Self::UnsupportedPlatform => {
                write!(f, "desktop switching is only supported on Windows")
            }
        }
    }
}

impl std::error::Error for DesktopSwitchError {}

/// Pure helper enforcing zero-capture-on-desktop-switch-failure for lock-screen GDI capture.
///
/// If `switch_desktop()` returns `Err`, `capture()` MUST NOT be invoked and the explicit error is
/// propagated to the caller.
pub fn capture_lock_screen_frame_with_switch<T, FSwitch, FCap>(
    switch_desktop: FSwitch,
    capture: FCap,
) -> anyhow::Result<T>
where
    FSwitch: FnOnce() -> Result<String, DesktopSwitchError>,
    FCap: FnOnce(&str) -> anyhow::Result<T>,
{
    let desktop_name = switch_desktop()
        .map_err(|err| anyhow::anyhow!("lock-screen desktop switch failed: {err}"))?;
    capture(&desktop_name)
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

/// Returns `true` when two Win32 desktop object names refer to the same non-empty desktop
/// (case-insensitive, trimmed).
pub fn desktop_names_equal(a: &str, b: &str) -> bool {
    let a_trimmed = a.trim();
    let b_trimmed = b.trim();
    !a_trimmed.is_empty() && a_trimmed.eq_ignore_ascii_case(b_trimmed)
}

/// Target desktop constraint for [`ThreadDesktopCache::ensure_switched`] and
/// [`transition_thread_desktop`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopSwitchPolicy {
    /// Attach the calling thread to whichever interactive input desktop is active.
    AnyActiveInput,
    /// Attach ONLY when the active input desktop is strictly `"Winlogon"`.
    WinlogonOnly,
}

/// Host-testable state machine governing per-thread desktop transitions and replaceable
/// `HDESK` ownership.
///
/// Eliminates Win32 `ERROR_BUSY` `HDESK` handle leaks on high-frequency (60–120Hz) input,
/// capture, and thumbnail loops:
/// 1. Fast-path returns `true` immediately when the thread's current desktop name already
///    matches the active input desktop name (zero switch-handle allocations or
///    `SetThreadDesktop` calls).
/// 2. Only when an actual desktop transition is needed: opens a switch handle, re-checks
///    `policy` on the opened handle (closing TOCTOU races), invokes `set_thread_desktop(new)`,
///    disarms the RAII guard, stores `new` as the thread's cached handle, and closes the
///    now-detached previous cached handle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadDesktopCache<H> {
    cached: Option<H>,
}

impl<H> Default for ThreadDesktopCache<H> {
    fn default() -> Self {
        Self::new()
    }
}

impl<H> ThreadDesktopCache<H> {
    pub const fn new() -> Self {
        Self { cached: None }
    }

    pub fn cached_handle(&self) -> Option<&H> {
        self.cached.as_ref()
    }
}

impl<H: Copy + PartialEq> ThreadDesktopCache<H> {
    /// Ensures the calling thread is attached to the target desktop under `policy`,
    /// updating `cached` and closing any previously attached handle only after
    /// `set_thread_desktop` detaches it.
    #[allow(clippy::too_many_arguments)]
    pub fn ensure_switched<G, QCur, QAct, Open, QHandle, Set, Disarm, Close>(
        &mut self,
        policy: DesktopSwitchPolicy,
        query_current_name: QCur,
        query_active_name: QAct,
        open_switch_desktop: Open,
        query_handle_name: QHandle,
        set_thread_desktop: Set,
        disarm_guard: Disarm,
        close_desktop: Close,
    ) -> bool
    where
        QCur: FnOnce() -> Option<String>,
        QAct: FnOnce() -> Option<String>,
        Open: FnOnce() -> Option<G>,
        QHandle: FnOnce(&G) -> Option<String>,
        Set: FnOnce(&G) -> bool,
        Disarm: FnOnce(G) -> H,
        Close: FnMut(H),
    {
        transition_thread_desktop(
            &mut self.cached,
            policy,
            query_current_name,
            query_active_name,
            open_switch_desktop,
            query_handle_name,
            set_thread_desktop,
            disarm_guard,
            close_desktop,
        )
    }
}

/// Core transition/caching state machine operating on a mutable `Option<H>` slot
/// (such as a `thread_local! RefCell<Option<HDESK>>` on Windows).
#[allow(clippy::too_many_arguments)]
pub fn transition_thread_desktop<H, G, QCur, QAct, Open, QHandle, Set, Disarm, Close>(
    cached: &mut Option<H>,
    policy: DesktopSwitchPolicy,
    query_current_name: QCur,
    query_active_name: QAct,
    open_switch_desktop: Open,
    query_handle_name: QHandle,
    set_thread_desktop: Set,
    disarm_guard: Disarm,
    mut close_desktop: Close,
) -> bool
where
    H: Copy + PartialEq,
    QCur: FnOnce() -> Option<String>,
    QAct: FnOnce() -> Option<String>,
    Open: FnOnce() -> Option<G>,
    QHandle: FnOnce(&G) -> Option<String>,
    Set: FnOnce(&G) -> bool,
    Disarm: FnOnce(G) -> H,
    Close: FnMut(H),
{
    let current_name = query_current_name();
    let active_name = query_active_name();

    if let Some(ref active) = active_name {
        if policy == DesktopSwitchPolicy::WinlogonOnly && !is_winlogon_desktop_name(active) {
            return false;
        }
        if let Some(ref current) = current_name
            && desktop_names_equal(current, active)
        {
            return true;
        }
    }

    let Some(guard) = open_switch_desktop() else {
        return false;
    };

    if policy == DesktopSwitchPolicy::WinlogonOnly {
        let Some(opened_name) = query_handle_name(&guard) else {
            drop(guard);
            return false;
        };
        if !is_winlogon_desktop_name(&opened_name) {
            drop(guard);
            return false;
        }
    }

    if !set_thread_desktop(&guard) {
        drop(guard);
        return false;
    }

    let new_handle = disarm_guard(guard);
    if let Some(prev_handle) = cached.replace(new_handle)
        && prev_handle != new_handle
    {
        close_desktop(prev_handle);
    }
    true
}

/// Switches the calling thread to the currently active Windows input desktop (`Default`, `Winlogon`,
/// or `Screen-saver`) and returns the verified desktop name or an explicit [`DesktopSwitchError`].
pub fn switch_current_thread_to_input_desktop_result() -> Result<String, DesktopSwitchError> {
    #[cfg(windows)]
    {
        windows_impl::switch_current_thread_desktop_result_win32(
            DesktopSwitchPolicy::AnyActiveInput,
        )
    }
    #[cfg(not(windows))]
    {
        Err(DesktopSwitchError::UnsupportedPlatform)
    }
}

/// Switches the calling thread strictly to `"Winlogon"` and returns `"Winlogon"` or an explicit
/// [`DesktopSwitchError`] (refusing `"Default"` or any other desktop).
pub fn switch_current_thread_to_winlogon_desktop_only_result() -> Result<String, DesktopSwitchError>
{
    #[cfg(windows)]
    {
        windows_impl::switch_current_thread_desktop_result_win32(DesktopSwitchPolicy::WinlogonOnly)
    }
    #[cfg(not(windows))]
    {
        Err(DesktopSwitchError::UnsupportedPlatform)
    }
}

/// Switches the calling thread to the currently active Windows input desktop (`Default`, `Winlogon`,
/// or `Screen-saver`) via `OpenInputDesktop` + `SetThreadDesktop`.
///
/// When running as `LocalSystem`, calling this on capture and input threads allows both GDI
/// lock-screen capture and `SendInput` to operate seamlessly across `WinSta0\Winlogon` and UAC
/// secure desktops. Always closes the opened `HDESK` handle cleanly.
pub fn switch_current_thread_to_input_desktop() -> bool {
    switch_current_thread_to_input_desktop_result().is_ok()
}

/// Opens the currently active Windows input desktop, verifies its `UOI_NAME` is strictly
/// `"Winlogon"` (refusing `"Default"` or any other desktop!), and attaches the calling thread
/// via `SetThreadDesktop`. Returns `false` if the active desktop is not `"Winlogon"` or if the
/// switch fails — guaranteeing Winlogon unlock typing can NEVER leak onto an unlocked desktop.
pub fn switch_current_thread_to_winlogon_desktop_only() -> bool {
    switch_current_thread_to_winlogon_desktop_only_result().is_ok()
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
    use super::{
        DesktopSwitchError, DesktopSwitchPolicy, LockStateSnapshot, is_winlogon_desktop_name,
        resolve_lock_state_v2, transition_thread_desktop,
    };
    use crate::service;
    use anyhow::{Context, Result};
    use std::cell::RefCell;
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
        GetThreadDesktop, GetUserObjectInformationW, HDESK, OpenInputDesktop, SetThreadDesktop,
        UOI_NAME,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::core::{BOOL, HRESULT, PWSTR, s, w};

    thread_local! {
        static THREAD_SWITCHED_DESKTOP: RefCell<Option<HDESK>> = const { RefCell::new(None) };
    }

    struct DesktopGuard(HDESK);

    impl DesktopGuard {
        /// Transfers ownership of the raw `HDESK` out of the guard without invoking `CloseDesktop`.
        /// Used strictly after `SetThreadDesktop` succeeds so the attached handle is retained in
        /// `THREAD_SWITCHED_DESKTOP` and closed only once a future transition detaches it.
        fn into_raw(mut self) -> HDESK {
            let raw = self.0;
            self.0 = HDESK::default();
            raw
        }
    }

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

    fn query_consent_ui_active_in_current_session_win32() -> Option<bool> {
        use windows::Win32::System::RemoteDesktop::{WTS_PROCESS_INFOW, WTSEnumerateProcessesW};

        let cur_sid = service::current_windows_session_id()?;
        let mut proc_ptr: *mut WTS_PROCESS_INFOW = std::ptr::null_mut();
        let mut count: u32 = 0;
        if unsafe {
            WTSEnumerateProcessesW(
                Some(WTS_CURRENT_SERVER_HANDLE),
                0,
                1,
                &mut proc_ptr,
                &mut count,
            )
        }
        .is_err()
        {
            return None;
        }
        let _guard = WtsMemoryGuard(proc_ptr as *mut c_void);
        if proc_ptr.is_null() || count == 0 {
            return Some(false);
        }
        let procs = unsafe { std::slice::from_raw_parts(proc_ptr, count as usize) };
        let mut found_consent = false;
        for proc_info in procs {
            if proc_info.SessionId != cur_sid || proc_info.pProcessName.is_null() {
                continue;
            }
            let name = unsafe { proc_info.pProcessName.to_string().unwrap_or_default() };
            let trimmed = name.trim();
            if trimmed.eq_ignore_ascii_case("consent.exe")
                || trimmed.eq_ignore_ascii_case("CredentialUIBroker.exe")
            {
                found_consent = true;
                break;
            }
        }
        Some(found_consent)
    }

    pub fn probe_lock_state_win32() -> LockStateSnapshot {
        let (desktop_name, open_denied) = query_input_desktop_name();
        let (wts_locked, suggested_username) = query_wts_session_lock_and_user();
        let service_unlock_available = service::is_running_as_system();
        let consent_ui_active = if desktop_name
            .as_deref()
            .is_some_and(is_winlogon_desktop_name)
            && wts_locked == Some(false)
        {
            query_consent_ui_active_in_current_session_win32()
        } else {
            None
        };
        resolve_lock_state_v2(
            desktop_name.as_deref(),
            open_denied,
            wts_locked,
            consent_ui_active,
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

    fn query_current_thread_desktop_name() -> Option<String> {
        // Per MSDN, the handle returned by `GetThreadDesktop` is owned by the system
        // and MUST NOT be passed to `CloseDesktop`.
        let hdesk = unsafe { GetThreadDesktop(GetCurrentThreadId()) }.ok()?;
        query_desktop_handle_name(hdesk)
    }

    pub fn switch_current_thread_desktop_result_win32(
        policy: DesktopSwitchPolicy,
    ) -> Result<String, DesktopSwitchError> {
        let (active_name, open_denied) = query_input_desktop_name();
        if open_denied {
            return Err(DesktopSwitchError::AccessDenied);
        }
        if let Some(ref active) = active_name
            && policy == DesktopSwitchPolicy::WinlogonOnly
            && !is_winlogon_desktop_name(active)
        {
            return Err(DesktopSwitchError::PolicyMismatch {
                active: active.clone(),
            });
        }
        let last_err: std::cell::RefCell<Option<DesktopSwitchError>> =
            std::cell::RefCell::new(None);
        let switched_ok = THREAD_SWITCHED_DESKTOP.with(|slot| {
            let mut cached = slot.borrow_mut();
            transition_thread_desktop(
                &mut cached,
                policy,
                query_current_thread_desktop_name,
                || active_name.clone(),
                || match open_active_input_desktop_for_switch() {
                    Some(g) => Some(g),
                    None => {
                        *last_err.borrow_mut() = Some(DesktopSwitchError::OpenFailed(
                            "OpenInputDesktop returned error".to_string(),
                        ));
                        None
                    }
                },
                |guard| query_desktop_handle_name(guard.0),
                |guard| match unsafe { SetThreadDesktop(guard.0) } {
                    Ok(()) => true,
                    Err(err) => {
                        debug!("SetThreadDesktop({policy:?}) failed: {err}");
                        *last_err.borrow_mut() =
                            Some(DesktopSwitchError::SetThreadDesktopFailed(err.to_string()));
                        false
                    }
                },
                DesktopGuard::into_raw,
                |old_hdesk| {
                    if !old_hdesk.is_invalid() {
                        unsafe {
                            let _ = CloseDesktop(old_hdesk);
                        }
                    }
                },
            )
        });
        if switched_ok {
            let resolved = query_current_thread_desktop_name()
                .or(active_name)
                .unwrap_or_else(|| "Default".to_string());
            if policy == DesktopSwitchPolicy::WinlogonOnly && !is_winlogon_desktop_name(&resolved) {
                return Err(DesktopSwitchError::PolicyMismatch { active: resolved });
            }
            Ok(resolved)
        } else {
            Err(last_err
                .into_inner()
                .unwrap_or_else(|| DesktopSwitchError::PolicyMismatch {
                    active: active_name.unwrap_or_else(|| "Unknown".to_string()),
                }))
        }
    }

    #[cfg(test)]
    pub fn switch_current_thread_to_input_desktop_win32() -> bool {
        switch_current_thread_desktop_result_win32(DesktopSwitchPolicy::AnyActiveInput).is_ok()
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
    fn resolves_five_state_desktop_without_false_uac_or_access_denied_lock_inference() {
        // 1. AccessDenied WITHOUT WTS lock confirmation MUST be AccessDenied (NEVER Locked!).
        let denied_no_wts = resolve_lock_state(None, true, None, false, "Alice".to_string());
        assert_eq!(denied_no_wts.state, DesktopState::AccessDenied);
        assert!(!denied_no_wts.locked);
        assert!(!denied_no_wts.secure_desktop);
        assert_eq!(denied_no_wts.desktop_name, "AccessDenied");
        assert!(!denied_no_wts.service_unlock_available);
        assert_eq!(denied_no_wts.suggested_username, "Alice");

        // 2. AccessDenied WITH explicit WTS_SESSIONSTATE_LOCK IS Locked (confirmed by WTS).
        let denied_wts_locked =
            resolve_lock_state(None, true, Some(true), false, "Alice".to_string());
        assert_eq!(denied_wts_locked.state, DesktopState::Locked);
        assert!(denied_wts_locked.locked);
        assert!(denied_wts_locked.secure_desktop);

        // 3. SYSTEM session agent inspecting Winlogon with WTS locked -> Locked.
        let sys_locked = resolve_lock_state(
            Some("Winlogon"),
            false,
            Some(true),
            true,
            "  Bob  ".to_string(),
        );
        assert_eq!(sys_locked.state, DesktopState::Locked);
        assert!(sys_locked.locked);
        assert!(sys_locked.secure_desktop);
        assert_eq!(sys_locked.desktop_name, "Winlogon");
        assert!(sys_locked.service_unlock_available);
        assert_eq!(sys_locked.suggested_username, "Bob");

        // 4. Winlogon name ALONE (without WTS unlocked + consent UI confirmation) MUST NOT infer SecurePrompt (UAC)!
        let winlogon_only =
            resolve_lock_state_v2(Some("Winlogon"), false, None, None, true, "Bob".to_string());
        assert_eq!(winlogon_only.state, DesktopState::Transitioning);
        assert!(!winlogon_only.locked);

        let winlogon_unlocked_no_consent = resolve_lock_state_v2(
            Some("Winlogon"),
            false,
            Some(false),
            Some(false),
            true,
            "Bob".to_string(),
        );
        assert_eq!(
            winlogon_unlocked_no_consent.state,
            DesktopState::Transitioning
        );

        // 5. Winlogon + WTS unlocked + consent UI active -> SecurePrompt (UAC).
        let uac = resolve_lock_state_v2(
            Some("Winlogon"),
            false,
            Some(false),
            Some(true),
            true,
            "Bob".to_string(),
        );
        assert_eq!(uac.state, DesktopState::SecurePrompt);
        assert!(!uac.locked);
        assert!(uac.secure_desktop);

        // 6. WTS locked while desktop name still reads Default -> Transitioning (mid-switch).
        let wts_transitioning =
            resolve_lock_state(Some("Default"), false, Some(true), true, String::new());
        assert_eq!(wts_transitioning.state, DesktopState::Transitioning);
        assert!(wts_transitioning.locked);
        assert!(!wts_transitioning.secure_desktop);

        // 7. Unknown/empty desktop without AccessDenied -> Transitioning.
        let unknown = resolve_lock_state(None, false, None, true, String::new());
        assert_eq!(unknown.state, DesktopState::Transitioning);
        assert!(!unknown.locked);

        // 8. Normal unlocked interactive desktop -> Interactive.
        let unlocked = resolve_lock_state(
            Some("Default"),
            false,
            Some(false),
            true,
            "Carol".to_string(),
        );
        assert_eq!(unlocked.state, DesktopState::Interactive);
        assert!(!unlocked.locked);
        assert!(!unlocked.secure_desktop);
        assert_eq!(unlocked.desktop_name, "Default");
    }

    #[test]
    fn desktop_coordinator_enforces_epoch_isolation_and_keyframe_gate() {
        let initial = LockStateSnapshot::default();
        let coord = DesktopCoordinator::new(
            1,
            &initial,
            DesktopCapabilities::from_system_privilege(true),
        );
        assert_eq!(coord.session_id(), 1);
        assert_eq!(coord.epoch(), 1);
        assert_eq!(coord.state(), DesktopState::Interactive);
        assert!(coord.allows_normal_input());
        assert!(coord.can_publish_video(1));
        assert!(coord.can_publish_snapshot(1));
        assert!(coord.can_publish_thumbnails(1));
        assert!(coord.can_publish_cursor(1));

        // Transition Interactive -> SecurePrompt: bumps epoch to 2, freezes normal input/video/snapshot/thumb/cursor.
        let uac = resolve_lock_state_v2(
            Some("Winlogon"),
            false,
            Some(false),
            Some(true),
            true,
            "Carol".into(),
        );
        let t1 = coord.on_state_change(&uac);
        assert!(t1.changed);
        assert_eq!(t1.desktop_epoch, 2);
        assert!(t1.release_held_inputs);
        assert!(t1.input_frozen);
        assert!(!coord.allows_normal_input());
        assert!(!coord.can_publish_video(1));
        assert!(!coord.can_publish_video(2));
        assert!(!coord.can_publish_snapshot(1));
        assert!(!coord.can_publish_thumbnails(1));
        assert!(!coord.can_publish_cursor(1));
        assert!(coord.can_publish_lock_still(2));
        assert!(!coord.can_publish_lock_still(1));

        // Return SecurePrompt -> Interactive: bumps epoch to 3, requires REAL new keyframe of epoch 3 before unfreezing input!
        let t2 = coord.on_state_change(&LockStateSnapshot::default());
        assert!(t2.changed);
        assert_eq!(t2.desktop_epoch, 3);
        assert!(t2.rebuild_interactive_capture);
        assert!(t2.input_frozen);
        assert!(coord.awaiting_interactive_keyframe());
        assert!(!coord.allows_normal_input());
        assert!(!coord.allows_cursor());
        assert!(!coord.allows_snapshot());
        assert!(!coord.allows_thumbnails());
        // Video of new epoch 3 is allowed to flow so the new keyframe can be delivered.
        assert!(coord.can_publish_video(3));
        assert!(!coord.can_publish_video(2));
        assert!(!coord.can_publish_lock_still(2));

        // Stale-epoch keyframe cannot unfreeze input.
        assert!(!coord.mark_interactive_keyframe_delivered(2));
        assert!(!coord.allows_normal_input());

        // Real epoch-3 keyframe unfreezes input & cursor & snapshot & thumbnails.
        assert!(coord.mark_interactive_keyframe_delivered(3));
        assert!(!coord.awaiting_interactive_keyframe());
        assert!(coord.allows_normal_input());
        assert!(coord.can_publish_cursor(3));
        assert!(coord.can_publish_snapshot(3));
        assert!(coord.can_publish_thumbnails(3));
    }

    #[test]
    fn capture_lock_screen_frame_with_switch_never_captures_when_switch_fails() {
        let mut captured = false;
        let res = capture_lock_screen_frame_with_switch(
            || Err(DesktopSwitchError::AccessDenied),
            |_| {
                captured = true;
                Ok(42usize)
            },
        );
        assert!(res.is_err());
        assert!(
            !captured,
            "capture callback MUST NEVER execute when desktop switch fails"
        );

        let ok = capture_lock_screen_frame_with_switch(
            || Ok("Winlogon".to_string()),
            |desk| Ok(desk.to_string()),
        )
        .unwrap();
        assert_eq!(ok, "Winlogon");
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
            state: DesktopState::Interactive,
            locked: false,
            secure_desktop: false,
            desktop_name: "Default".to_string(),
            service_unlock_available: true,
            suggested_username: "UserA".to_string(),
        };
        let locked = LockStateSnapshot {
            state: DesktopState::Locked,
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
                state: DesktopState::Locked,
                locked: true,
                secure_desktop: true,
                desktop_name: "Winlogon".to_string(),
                service_unlock_available: true,
                suggested_username: "DemoUser".to_string(),
            },
            LockStateSnapshot {
                state: DesktopState::Locked,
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

    #[test]
    fn thread_desktop_cache_fast_paths_same_desktop_and_closes_only_detached_handles() {
        use std::cell::RefCell;
        use std::rc::Rc;

        #[derive(Clone)]
        struct FakeGuard {
            handle: u32,
            disarmed: bool,
            closed: Rc<RefCell<Vec<u32>>>,
        }

        impl FakeGuard {
            fn into_raw(mut self) -> u32 {
                self.disarmed = true;
                self.handle
            }
        }

        impl Drop for FakeGuard {
            fn drop(&mut self) {
                if !self.disarmed {
                    self.closed.borrow_mut().push(self.handle);
                }
            }
        }

        let mut cache: ThreadDesktopCache<u32> = ThreadDesktopCache::new();
        let closed = Rc::new(RefCell::new(Vec::<u32>::new()));
        let current_desktop = RefCell::new("Default".to_string());
        let mut next_handle = 100u32;

        // 1. Fast-path: already on "Default" while active input is "Default" -> zero switch opens!
        for _ in 0..1_000 {
            let mut opened = false;
            let mut set_called = false;
            let ok = cache.ensure_switched(
                DesktopSwitchPolicy::AnyActiveInput,
                || Some(current_desktop.borrow().clone()),
                || Some("Default".to_string()),
                || {
                    opened = true;
                    None::<FakeGuard>
                },
                |_| unreachable!(),
                |_| {
                    set_called = true;
                    true
                },
                FakeGuard::into_raw,
                |h| closed.borrow_mut().push(h),
            );
            assert!(ok);
            assert!(!opened, "fast path must never open a switch HDESK");
            assert!(!set_called, "fast path must never call SetThreadDesktop");
        }
        assert_eq!(cache.cached_handle(), None);
        assert!(closed.borrow().is_empty());

        // 2. WinlogonOnly rejects non-Winlogon fast without opening any switch handle.
        let mut opened_on_reject = false;
        let rejected = cache.ensure_switched(
            DesktopSwitchPolicy::WinlogonOnly,
            || Some(current_desktop.borrow().clone()),
            || Some("Default".to_string()),
            || {
                opened_on_reject = true;
                None::<FakeGuard>
            },
            |_| unreachable!(),
            |_| true,
            FakeGuard::into_raw,
            |h| closed.borrow_mut().push(h),
        );
        assert!(!rejected);
        assert!(!opened_on_reject);

        // 3. Transition Default -> Winlogon: opens #100, attaches, caches #100, does NOT close #100!
        let closed_ref = Rc::clone(&closed);
        let ok = cache.ensure_switched(
            DesktopSwitchPolicy::WinlogonOnly,
            || Some(current_desktop.borrow().clone()),
            || Some("Winlogon".to_string()),
            || {
                let h = next_handle;
                next_handle += 1;
                Some(FakeGuard {
                    handle: h,
                    disarmed: false,
                    closed: Rc::clone(&closed_ref),
                })
            },
            |_| Some("Winlogon".to_string()),
            |_| {
                *current_desktop.borrow_mut() = "Winlogon".to_string();
                true
            },
            FakeGuard::into_raw,
            |h| closed.borrow_mut().push(h),
        );
        assert!(ok);
        assert_eq!(cache.cached_handle(), Some(&100));
        assert!(
            closed.borrow().is_empty(),
            "attached handle #100 must remain open while thread is bound to it"
        );

        // 4. Subsequent WinlogonOnly call while already on Winlogon takes fast path (no new handle).
        let ok_fast_winlogon = cache.ensure_switched(
            DesktopSwitchPolicy::WinlogonOnly,
            || Some(current_desktop.borrow().clone()),
            || Some("Winlogon".to_string()),
            || -> Option<FakeGuard> { panic!("must fast-path when already on Winlogon") },
            |_| unreachable!(),
            |_| unreachable!(),
            FakeGuard::into_raw,
            |h| closed.borrow_mut().push(h),
        );
        assert!(ok_fast_winlogon);
        assert_eq!(cache.cached_handle(), Some(&100));

        // 5. Failed SetThreadDesktop closes ONLY the newly opened unattached #101 and preserves #100!
        let closed_ref = Rc::clone(&closed);
        let failed = cache.ensure_switched(
            DesktopSwitchPolicy::AnyActiveInput,
            || Some(current_desktop.borrow().clone()),
            || Some("Default".to_string()),
            || {
                let h = next_handle;
                next_handle += 1;
                Some(FakeGuard {
                    handle: h,
                    disarmed: false,
                    closed: Rc::clone(&closed_ref),
                })
            },
            |_| Some("Default".to_string()),
            |_| false,
            FakeGuard::into_raw,
            |h| closed.borrow_mut().push(h),
        );
        assert!(!failed);
        assert_eq!(cache.cached_handle(), Some(&100));
        assert_eq!(*closed.borrow(), vec![101]);

        // 6. TOCTOU WinlogonOnly check: active raced to Default before open -> guard closes #102.
        let closed_ref = Rc::clone(&closed);
        let toctou_rejected = cache.ensure_switched(
            DesktopSwitchPolicy::WinlogonOnly,
            || Some("Default".to_string()),
            || Some("Winlogon".to_string()),
            || {
                let h = next_handle;
                next_handle += 1;
                Some(FakeGuard {
                    handle: h,
                    disarmed: false,
                    closed: Rc::clone(&closed_ref),
                })
            },
            |_| Some("Default".to_string()),
            |_| panic!("must never call SetThreadDesktop when opened handle is not Winlogon"),
            FakeGuard::into_raw,
            |h| closed.borrow_mut().push(h),
        );
        assert!(!toctou_rejected);
        assert_eq!(cache.cached_handle(), Some(&100));
        assert_eq!(*closed.borrow(), vec![101, 102]);

        // 7. Transition Winlogon -> Default: attaches #103, caches #103, and closes detached #100!
        let closed_ref = Rc::clone(&closed);
        let ok_back = cache.ensure_switched(
            DesktopSwitchPolicy::AnyActiveInput,
            || Some(current_desktop.borrow().clone()),
            || Some("Default".to_string()),
            || {
                let h = next_handle;
                next_handle += 1;
                Some(FakeGuard {
                    handle: h,
                    disarmed: false,
                    closed: Rc::clone(&closed_ref),
                })
            },
            |_| Some("Default".to_string()),
            |_| {
                *current_desktop.borrow_mut() = "Default".to_string();
                true
            },
            FakeGuard::into_raw,
            |h| closed.borrow_mut().push(h),
        );
        assert!(ok_back);
        assert_eq!(cache.cached_handle(), Some(&103));
        assert_eq!(*closed.borrow(), vec![101, 102, 100]);

        // 8. 500 alternating Winlogon <-> Default transitions keep at most 1 handle live!
        for step in 0..500u32 {
            let target = if step % 2 == 0 { "Winlogon" } else { "Default" };
            let closed_ref = Rc::clone(&closed);
            let ok = cache.ensure_switched(
                DesktopSwitchPolicy::AnyActiveInput,
                || Some(current_desktop.borrow().clone()),
                || Some(target.to_string()),
                || {
                    let h = next_handle;
                    next_handle += 1;
                    Some(FakeGuard {
                        handle: h,
                        disarmed: false,
                        closed: Rc::clone(&closed_ref),
                    })
                },
                |_| Some(target.to_string()),
                |_| {
                    *current_desktop.borrow_mut() = target.to_string();
                    true
                },
                FakeGuard::into_raw,
                |h| closed.borrow_mut().push(h),
            );
            assert!(ok);
        }
        let total_opened = (next_handle - 100) as usize;
        let total_closed = closed.borrow().len();
        assert_eq!(
            total_opened - total_closed,
            1,
            "exactly 1 currently attached handle may remain live regardless of transition count"
        );
    }

    #[cfg(windows)]
    #[test]
    fn switch_input_desktop_1000_times_keeps_process_handle_count_bounded() {
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

        fn process_handle_count() -> u32 {
            let mut count: u32 = 0;
            unsafe {
                GetProcessHandleCount(GetCurrentProcess(), &mut count)
                    .expect("GetProcessHandleCount must succeed");
            }
            count
        }

        // Warm up once before taking baseline measurement.
        let _ = windows_impl::switch_current_thread_to_input_desktop_win32();

        let mut last_before = 0u32;
        let mut last_after = 0u32;
        for attempt in 0..3 {
            let before = process_handle_count();
            for _ in 0..1_000 {
                let _ = windows_impl::switch_current_thread_to_input_desktop_win32();
            }
            let after = process_handle_count();
            last_before = before;
            last_after = after;
            if after.saturating_sub(before) <= 1 {
                return;
            }
            if attempt < 2 {
                thread::sleep(Duration::from_millis(15));
            }
        }
        panic!(
            "HDESK handle leak detected across 1,000 switch_current_thread_to_input_desktop_win32() calls: before={last_before}, after={last_after}, delta={}",
            last_after.saturating_sub(last_before)
        );
    }
}
