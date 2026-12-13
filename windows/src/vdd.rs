//! Dynamic Windows Virtual Display Driver (IddCx) management for Vela.
//!
//! Brings macOS `CGVirtualDisplay`-class capabilities to Windows 10/11 when an IddCx
//! virtual display driver (`SudoVDA` / `SudoMaker`, `MTT Virtual-Display-Driver`,
//! `Parsec VDD`, or `IddSampleDriver`) is installed:
//! - Automatic IddCx driver classification (`VddDriverKind`) + `HKLM\SOFTWARE\SudoMaker\SudoVDA` detection
//! - Dynamic resolution, portrait/landscape orientation, refresh rate (60/90/120Hz+),
//!   per-monitor DPI scale (via CCD `DisplayConfigSetDeviceInfo`), and macOS-parity placement
//!   (`Corner`, `Right`, `Left`)
//! - Atomic `DEVMODEW` snapshots & automatic RAII `Drop` restoration so crashes or disconnects
//!   never leave orphaned display resolution, layout, or DPI changes
//! - Strict primary-physical-monitor protection (`allow_physical_resize` defaults to `false`).

use crate::config;
use crate::display::{
    MonitorDescriptor, VIRTUAL_DISPLAY_GUIDE_URL, enumerate_monitors, find_primary_monitor,
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
#[cfg(windows)]
use tracing::info;
use tracing::warn;
use vela_protocol::Orientation;

/// Official SudoMaker SudoVDA releases page surfaced in guided installer UI.
pub const SUDOVDA_RELEASE_URL: &str = "https://github.com/SudoMaker/SudoVDA/releases";

/// Official MTT Virtual-Display-Driver guided installer URL.
pub const VDD_GUIDE_URL: &str = VIRTUAL_DISPLAY_GUIDE_URL;

/// Windows registry key created/used by SudoMaker's SudoVDA driver.
pub const SUDOVDA_REGISTRY_SUBKEY: &str = r"SOFTWARE\SudoMaker\SudoVDA";

/// Windows Display Adapter Class registry key enumerating all installed display drivers
/// (remains readable even inside RDP sessions where `EnumDisplayDevicesW` hides console adapters).
pub const DISPLAY_CLASS_REGISTRY_SUBKEY: &str =
    r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";

/// Windows standard DPI percentage ladder used by CCD relative DPI scaling.
const WINDOWS_DPI_SCALE_STEPS: &[u32] =
    &[100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

/// Windows `DEVMODEW` display orientation raw constants (matching `DMDO_*`).
pub const DMDO_DEFAULT_RAW: u32 = 0;
pub const DMDO_90_RAW: u32 = 1;
pub const DMDO_180_RAW: u32 = 2;
pub const DMDO_270_RAW: u32 = 3;

/// Classification of installed Windows IddCx virtual display drivers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VddDriverKind {
    /// SudoMaker Virtual Display Adapter (`SudoVDA` / Apollo virtual display).
    SudoVda,
    /// MikeTheTech / VirtualDrivers `Virtual-Display-Driver` (`MttVDD`).
    MttVdd,
    /// Parsec Virtual Display Driver (`Parsec VDD`).
    ParsecVdd,
    /// Generic Microsoft `IddSampleDriver` or other IddCx virtual display adapter.
    GenericIdd,
    /// No virtual display driver detected.
    #[default]
    None,
}

impl VddDriverKind {
    /// Returns `true` when any supported virtual display driver is available.
    pub fn is_available(self) -> bool {
        !matches!(self, Self::None)
    }

    /// Human-readable driver label for Settings UI and diagnostics.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::SudoVda => "SudoMaker Virtual Display (SudoVDA)",
            Self::MttVdd => "MTT Virtual Display Driver",
            Self::ParsecVdd => "Parsec Virtual Display",
            Self::GenericIdd => "Indirect Display Driver (IddCx)",
            Self::None => "None",
        }
    }

    /// Recommended setup/download URL for this driver kind.
    pub fn guide_url(self) -> &'static str {
        match self {
            Self::SudoVda => SUDOVDA_RELEASE_URL,
            _ => VDD_GUIDE_URL,
        }
    }

    /// Priority rank when multiple virtual display drivers are present (higher wins).
    fn priority(self) -> u8 {
        match self {
            Self::SudoVda => 4,
            Self::MttVdd => 3,
            Self::ParsecVdd => 2,
            Self::GenericIdd => 1,
            Self::None => 0,
        }
    }
}

/// Relative placement of the virtual monitor against the primary physical monitor.
///
/// Mirrors macOS `VelaDisplayPlacement` (`corner`, `right`, `left`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayPlacement {
    /// Diagonal corner contact (`(main.right, main.bottom)`) so the physical mouse never
    /// accidentally wanders onto the phone/tablet screen (default for phones).
    #[default]
    Corner,
    /// Flush right edge (`(main.right, main.top)`), matching Sidecar-style seamless pointer glide.
    Right,
    /// Flush left edge (`(main.left - virt_w, main.top)`).
    Left,
}

impl DisplayPlacement {
    /// Parses wire string (`"corner"`, `"right"`, `"left"`), defaulting safely to `Corner`.
    pub fn from_wire(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "right" => Self::Right,
            "left" => Self::Left,
            _ => Self::Corner,
        }
    }

    /// Returns canonical wire string matching macOS & Android protocol values.
    pub fn wire_value(self) -> &'static str {
        match self {
            Self::Corner => "corner",
            Self::Right => "right",
            Self::Left => "left",
        }
    }
}

/// Desired virtual display configuration requested by a connected client session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualDisplaySpec {
    pub width: u16,
    pub height: u16,
    pub refresh_hz: u16,
    pub scale: u8,
    pub orientation: Orientation,
    pub placement: DisplayPlacement,
}

impl Default for VirtualDisplaySpec {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            scale: 1,
            orientation: Orientation::Landscape,
            placement: DisplayPlacement::Corner,
        }
    }
}

impl VirtualDisplaySpec {
    /// Returns a sanitized copy with clamped even dimensions matching `orientation`,
    /// clamped `scale` (`1..=3`), and clamped `refresh_hz` (`30..=240`).
    pub fn normalized(self) -> Self {
        let (width, height) =
            normalize_target_dimensions(self.width, self.height, self.orientation);
        Self {
            width,
            height,
            refresh_hz: normalize_refresh_hz(self.refresh_hz),
            scale: self.scale.clamp(1, 3),
            orientation: self.orientation,
            placement: self.placement,
        }
    }
}

/// Pure-Rust representation of one display mode enumerated via `EnumDisplaySettingsExW`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayModeCandidate {
    pub width: u16,
    pub height: u16,
    pub refresh_hz: u16,
    pub orientation_raw: u32,
}

fn default_true() -> bool {
    true
}

/// Snapshot of a display's pre-session geometry, mode, orientation, and DPI relative step.
/// Persisted atomically to disk before mutating a display so unexpected crashes / power loss
/// automatically restore the user's pre-session display layout on next boot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplaySnapshot {
    pub device_name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub pos_x: i32,
    pub pos_y: i32,
    pub orientation_raw: u32,
    pub dpi_scale_rel: Option<i32>,
    /// Whether display mode/position/orientation still needs restoration.
    /// Defaults to `true` when deserializing legacy v0.6.0 recovery files.
    #[serde(default = "default_true")]
    pub pending_mode_restore: bool,
    /// Whether DPI scaling still needs restoration (effective only when `dpi_scale_rel.is_some()`).
    /// Defaults to `true` when deserializing legacy v0.6.0 recovery files.
    #[serde(default = "default_true")]
    pub pending_dpi_restore: bool,
}

impl DisplaySnapshot {
    /// Returns `true` when display mode/geometry still needs to be restored.
    pub fn needs_mode_restore(&self) -> bool {
        self.pending_mode_restore
    }

    /// Returns `true` when a saved DPI scale step still needs to be restored.
    pub fn needs_dpi_restore(&self) -> bool {
        self.pending_dpi_restore && self.dpi_scale_rel.is_some()
    }

    /// Returns `true` when any display mode or DPI restoration remains pending.
    pub fn has_pending_restore(&self) -> bool {
        self.needs_mode_restore() || self.needs_dpi_restore()
    }
}

/// Outcome of attempting to restore a persisted pre-session [`DisplaySnapshot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotRestoreStatus {
    /// All pending mode and DPI settings were restored cleanly; snapshot file has been cleared.
    Complete,
    /// One component restored while another failed; snapshot file was updated in place with
    /// only the un-restored component(s) remaining pending for retry.
    Partial {
        mode_restored: bool,
        dpi_restored: bool,
    },
    /// No pending component succeeded (e.g. monitor temporarily detached); snapshot file was
    /// preserved on disk for retry once the display becomes available again.
    Failed,
}

/// Detailed result of [`execute_snapshot_restore_at`], pairing status with any remaining snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotRestoreAttempt {
    pub status: SnapshotRestoreStatus,
    pub remaining: Option<DisplaySnapshot>,
}

/// Persists a pre-session [`DisplaySnapshot`] atomically to `path` for crash recovery.
pub fn save_recovery_snapshot_to(path: &Path, snapshot: &DisplaySnapshot) -> anyhow::Result<()> {
    let json = serde_json::to_string_pretty(snapshot)?;
    config::write_file_atomic_hardened(path, format!("{json}\n").as_bytes())
}

/// Reads an orphaned crash-recovery [`DisplaySnapshot`] from `path`, if present and valid.
pub fn load_recovery_snapshot_from(path: &Path) -> Option<DisplaySnapshot> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Removes a persisted crash-recovery snapshot at `path` (best-effort).
pub fn clear_recovery_snapshot_at(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// Shared recovery state machine used by both exit restore (`restore_and_release`) and startup
/// crash recovery (`recover_orphaned_snapshot_detailed`). Distinguishes complete, partial, and
/// failed recovery, clearing `path` ONLY when every pending component succeeds and persisting
/// remaining un-restored fields atomically otherwise.
pub fn execute_snapshot_restore_at<FMode, FDpi>(
    path: &Path,
    snap: &DisplaySnapshot,
    restore_mode: FMode,
    restore_dpi: FDpi,
) -> SnapshotRestoreAttempt
where
    FMode: FnOnce(&DisplaySnapshot) -> Result<(), i32>,
    FDpi: FnOnce(&DisplaySnapshot, i32) -> bool,
{
    let mut next = snap.clone();
    if next.dpi_scale_rel.is_none() {
        next.pending_dpi_restore = false;
    }

    let need_mode = next.needs_mode_restore();
    let need_dpi = next.needs_dpi_restore();

    if !need_mode && !need_dpi {
        clear_recovery_snapshot_at(path);
        return SnapshotRestoreAttempt {
            status: SnapshotRestoreStatus::Complete,
            remaining: None,
        };
    }

    let mut mode_restored = false;
    let mut dpi_restored = false;

    if need_mode {
        match restore_mode(&next) {
            Ok(()) => {
                next.pending_mode_restore = false;
                mode_restored = true;
            }
            Err(code) => {
                warn!(
                    "Display mode restore failed for '{}' ({}x{}@{}Hz at ({}, {}), DISP_CHANGE={code}); retaining snapshot for retry",
                    next.device_name,
                    next.width,
                    next.height,
                    next.refresh_hz,
                    next.pos_x,
                    next.pos_y
                );
            }
        }
    }

    if need_dpi && let Some(orig_dpi_rel) = next.dpi_scale_rel {
        if restore_dpi(&next, orig_dpi_rel) {
            next.pending_dpi_restore = false;
            dpi_restored = true;
        } else {
            warn!(
                "Display DPI restore failed for '{}' (relative step {orig_dpi_rel}); retaining snapshot for retry",
                next.device_name
            );
        }
    }

    if !next.has_pending_restore() {
        clear_recovery_snapshot_at(path);
        return SnapshotRestoreAttempt {
            status: SnapshotRestoreStatus::Complete,
            remaining: None,
        };
    }

    if let Err(err) = save_recovery_snapshot_to(path, &next) {
        warn!(
            "Failed to persist remaining VDD recovery snapshot to {}: {err:#}",
            path.display()
        );
    }

    let status = if mode_restored || dpi_restored {
        SnapshotRestoreStatus::Partial {
            mode_restored,
            dpi_restored,
        }
    } else {
        SnapshotRestoreStatus::Failed
    };

    SnapshotRestoreAttempt {
        status,
        remaining: Some(next),
    }
}

/// Checks for an orphaned pre-session `DisplaySnapshot` at `path` and executes recovery using the
/// provided restore callbacks, returning `None` if no snapshot exists.
pub fn recover_orphaned_snapshot_at_with_ops<FMode, FDpi>(
    path: &Path,
    restore_mode: FMode,
    restore_dpi: FDpi,
) -> Option<SnapshotRestoreStatus>
where
    FMode: FnOnce(&DisplaySnapshot) -> Result<(), i32>,
    FDpi: FnOnce(&DisplaySnapshot, i32) -> bool,
{
    let snap = load_recovery_snapshot_from(path)?;
    Some(execute_snapshot_restore_at(path, &snap, restore_mode, restore_dpi).status)
}

/// Checks for an orphaned pre-session `DisplaySnapshot` persisted before an unclean exit / crash
/// or a previous partial/failed restore, attempts to restore only remaining pending components,
/// and removes the recovery file ONLY upon complete success.
pub fn recover_orphaned_snapshot_detailed() -> Option<SnapshotRestoreStatus> {
    let path = config::vdd_recovery_snapshot_path(crate::service::is_running_as_system());
    recover_orphaned_snapshot_at_with_ops(
        &path,
        |snap| {
            #[cfg(windows)]
            {
                if snap.width < 360 || snap.height < 360 {
                    return Err(-2); // DISP_CHANGE_BADMODE
                }
                let (Ok(w), Ok(h), Ok(hz)) = (
                    u16::try_from(snap.width),
                    u16::try_from(snap.height),
                    u16::try_from(snap.refresh_hz.clamp(24, 480)),
                ) else {
                    return Err(-2);
                };
                windows_impl::apply_devmode_win32(
                    &snap.device_name,
                    w,
                    h,
                    hz,
                    snap.pos_x,
                    snap.pos_y,
                    snap.orientation_raw,
                )?;
                info!(
                    "Recovered orphaned display mode for '{}' ({}x{}@{}Hz at ({}, {}))",
                    snap.device_name, w, h, hz, snap.pos_x, snap.pos_y
                );
                Ok(())
            }
            #[cfg(not(windows))]
            {
                let _ = snap;
                Ok(())
            }
        },
        |snap, orig_dpi_rel| {
            #[cfg(windows)]
            {
                windows_impl::set_dpi_scale_rel_win32(&snap.device_name, orig_dpi_rel)
            }
            #[cfg(not(windows))]
            {
                let _ = (snap, orig_dpi_rel);
                true
            }
        },
    )
}

/// Convenience wrapper returning `true` ONLY when an orphaned snapshot existed and was
/// **completely** restored (partial/failed restores retain the snapshot on disk and return `false`).
pub fn recover_orphaned_snapshot() -> bool {
    matches!(
        recover_orphaned_snapshot_detailed(),
        Some(SnapshotRestoreStatus::Complete)
    )
}

/// Active virtual display descriptor returned after `ensure_display` succeeds on a VDD monitor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveVirtualDisplay {
    pub driver: VddDriverKind,
    pub monitor: MonitorDescriptor,
    pub applied_spec: VirtualDisplaySpec,
    pub dpi_applied: bool,
}

/// Result of `VirtualDisplayManager::ensure_display`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VirtualDisplayResult {
    /// A real Windows virtual display monitor is active and configured.
    VirtualActive(ActiveVirtualDisplay),
    /// No active virtual display was found (or could not be modified) and physical resize
    /// was NOT enabled: the physical monitor was left completely untouched.
    FallbackPhysical {
        driver_detected: VddDriverKind,
        monitor: Option<MonitorDescriptor>,
        reason: String,
    },
    /// Explicit opt-in (`allow_physical_resize == true`) applied settings to a physical monitor.
    PhysicalConfigured {
        monitor: MonitorDescriptor,
        applied_spec: VirtualDisplaySpec,
        dpi_applied: bool,
    },
}

impl VirtualDisplayResult {
    /// Returns the target `MonitorDescriptor` selected for capture & input binding.
    pub fn monitor(&self) -> Option<&MonitorDescriptor> {
        match self {
            Self::VirtualActive(a) => Some(&a.monitor),
            Self::FallbackPhysical { monitor, .. } => monitor.as_ref(),
            Self::PhysicalConfigured { monitor, .. } => Some(monitor),
        }
    }

    /// Returns the target Win32 device name (e.g. `\\.\DISPLAY2`), if known.
    pub fn device_name(&self) -> Option<&str> {
        self.monitor().map(|m| m.device_name.as_str())
    }

    /// Returns `true` when streaming from a genuine virtual display monitor.
    pub fn is_virtual(&self) -> bool {
        matches!(self, Self::VirtualActive(_))
    }

    /// Returns `(left, top, width, height)` desktop pixel bounds for the chosen monitor.
    pub fn bounds(&self) -> (i32, i32, i32, i32) {
        match self.monitor() {
            Some(m) => (m.left, m.top, i32::from(m.width), i32::from(m.height)),
            None => (0, 0, 1920, 1080),
        }
    }
}

/// Classifies an IddCx virtual display driver from its adapter/monitor string and PnP device ID.
pub fn detect_driver_kind(adapter_string: &str, device_id: &str) -> VddDriverKind {
    let combined = format!(
        "{} {}",
        adapter_string.to_ascii_lowercase(),
        device_id.to_ascii_lowercase()
    );

    if combined.contains("sudovda")
        || combined.contains("sudomaker")
        || combined.contains("apollo virtual")
    {
        return VddDriverKind::SudoVda;
    }
    if combined.contains("mttvdd")
        || combined.contains("mtt virtual")
        || combined.contains("virtual-display-driver")
        || combined.contains("mike the tech")
        || combined.contains("mikethetech")
    {
        return VddDriverKind::MttVdd;
    }
    if combined.contains("parsec virtual")
        || combined.contains("parsec vdd")
        || combined.contains("parsecvdd")
    {
        return VddDriverKind::ParsecVdd;
    }
    if combined.contains("iddsampledriver")
        || combined.contains("iddcx")
        || combined.contains("indirect display")
        || combined.contains("virtual display")
        || combined.contains("usb mobile monitor")
        || combined.contains("spacedesk")
        || combined.contains("amyuni")
    {
        return VddDriverKind::GenericIdd;
    }
    VddDriverKind::None
}

/// Detects the highest-priority virtual display driver present in a slice of monitor descriptors.
pub fn detect_driver_kind_from_monitors(monitors: &[MonitorDescriptor]) -> VddDriverKind {
    monitors
        .iter()
        .map(|m| detect_driver_kind(&m.adapter_string, &m.device_name))
        .max_by_key(|k| k.priority())
        .unwrap_or(VddDriverKind::None)
}

/// Probes the local Windows host for installed IddCx virtual display drivers (active monitors,
/// inactive `EnumDisplayDevicesW` adapters, Display Class registry for RDP/detached VDDs, and
/// `HKLM\SOFTWARE\SudoMaker\SudoVDA` registry).
pub fn detect_installed_vdd_driver() -> VddDriverKind {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut best = detect_driver_kind_from_monitors(&enumerate_monitors());
    #[cfg(windows)]
    {
        let adapter_kind = windows_impl::detect_driver_from_all_adapters_win32();
        if adapter_kind.priority() > best.priority() {
            best = adapter_kind;
        }
        let reg_class_kind = windows_impl::detect_driver_from_display_class_registry_win32();
        if reg_class_kind.priority() > best.priority() {
            best = reg_class_kind;
        }
        if windows_impl::has_sudovda_registry_key()
            && VddDriverKind::SudoVda.priority() > best.priority()
        {
            best = VddDriverKind::SudoVda;
        }
    }
    best
}

/// Normalizes target `(width, height)` into safe even pixel dimensions obeying `orientation`.
///
/// - Clamps the longer side to `640..=3840` and the shorter side to `360..=2400`.
/// - Rounds both sides down to even integers (`& !1`) for NV12/P010 encoder alignment.
/// - Guarantees `w < h` for `Orientation::Portrait` (when sides are unequal) and `w >= h`
///   for `Orientation::Landscape`.
pub fn normalize_target_dimensions(
    width: u16,
    height: u16,
    orientation: Orientation,
) -> (u16, u16) {
    let raw_w = if width == 0 { 1920 } else { width };
    let raw_h = if height == 0 { 1080 } else { height };
    let raw_long = raw_w.max(raw_h);
    let raw_short = raw_w.min(raw_h);

    let clamped_long = (raw_long.clamp(640, 3840)) & !1;
    let clamped_short = (raw_short.clamp(360, 2400)) & !1;

    match orientation {
        Orientation::Portrait => {
            if clamped_short < clamped_long {
                (clamped_short, clamped_long)
            } else {
                // Degenerate square input requested as portrait: keep strictly w < h
                // by nudging width down by 2px if needed while remaining >= 360 and even.
                (
                    (clamped_short.saturating_sub(2)).max(360) & !1,
                    clamped_long,
                )
            }
        }
        Orientation::Landscape => (clamped_long, clamped_short),
    }
}

/// Normalizes a requested refresh rate into a safe display range (`30..=240` Hz; `0` -> `60`).
pub fn normalize_refresh_hz(hz: u16) -> u16 {
    if hz == 0 { 60 } else { hz.clamp(30, 240) }
}

/// Computes the virtual monitor's top-left desktop origin `(x, y)` relative to the primary display.
///
/// `main_bounds` is `(left, top, width, height)`:
/// - `DisplayPlacement::Corner`: `(main_right, main_bottom)` — non-overlapping diagonal corner
///   touch so the physical mouse never drifts accidentally into the phone/tablet screen.
/// - `DisplayPlacement::Right`: `(main_right, main_top)` — flush right edge.
/// - `DisplayPlacement::Left`: `(main_left - virt_width, main_top)` — flush left edge.
pub fn compute_virtual_placement_origin(
    main_bounds: (i32, i32, i32, i32),
    virt_width: u16,
    _virt_height: u16,
    placement: DisplayPlacement,
) -> (i32, i32) {
    let (main_left, main_top, main_width, main_height) = main_bounds;
    let main_right = main_left.saturating_add(main_width.max(1));
    let main_bottom = main_top.saturating_add(main_height.max(1));

    match placement {
        DisplayPlacement::Corner => (main_right, main_bottom),
        DisplayPlacement::Right => (main_right, main_top),
        DisplayPlacement::Left => (main_left.saturating_sub(i32::from(virt_width)), main_top),
    }
}

/// Converts Windows CCD `(min_scale_rel, cur_scale_rel)` relative indices into a concrete
/// DPI scaling percentage (e.g. `100`, `125`, `150`, `200`, `300`).
pub fn ccd_relative_dpi_to_percent(min_scale_rel: i32, cur_scale_rel: i32) -> u32 {
    let max_idx = (WINDOWS_DPI_SCALE_STEPS.len() - 1) as i32;
    let recommended_idx = (-min_scale_rel).clamp(0, max_idx);
    let cur_idx = (recommended_idx + cur_scale_rel).clamp(0, max_idx) as usize;
    WINDOWS_DPI_SCALE_STEPS[cur_idx]
}

/// Queries the current per-monitor DPI scaling percentage (e.g. `150`, `200`) for `device_name`
/// via Windows CCD `DISPLAYCONFIG_DEVICE_INFO_GET_DPI_SCALE`.
pub fn query_monitor_dpi_percent(device_name: &str) -> Option<u32> {
    #[cfg(windows)]
    {
        let (min_rel, cur_rel, _) = windows_impl::get_dpi_scale_info_win32(device_name)?;
        Some(ccd_relative_dpi_to_percent(min_rel, cur_rel))
    }
    #[cfg(not(windows))]
    {
        let _ = device_name;
        None
    }
}

/// Computes the Windows CCD relative DPI scale step (`scaleRel`) for `target_scale` (`1`, `2`, `3`).
///
/// Windows CCD encodes `scaleRel = 0` as the display's recommended DPI and `min_scale_rel` as 100%
/// (index `0` in `WINDOWS_DPI_SCALE_STEPS`). Returns the target relative step clamped to
/// `[min_scale_rel, max_scale_rel]`.
pub fn compute_relative_dpi_scale_step(
    target_scale: u8,
    min_scale_rel: i32,
    max_scale_rel: i32,
) -> i32 {
    let target_pct = u32::from(target_scale.clamp(1, 3)) * 100;
    let target_idx = WINDOWS_DPI_SCALE_STEPS
        .iter()
        .position(|&pct| pct == target_pct)
        .unwrap_or(0) as i32;
    let recommended_idx = (-min_scale_rel).clamp(0, (WINDOWS_DPI_SCALE_STEPS.len() - 1) as i32);
    let desired_rel = target_idx - recommended_idx;
    desired_rel.clamp(min_scale_rel, max_scale_rel)
}

/// Builds the truthful applied [`VirtualDisplaySpec`] from the live OS [`MonitorDescriptor`]
/// readback after applying mode + DPI changes, NEVER substituting the requested `norm.scale`
/// when Windows CCD clamped or ignored the DPI step.
pub fn build_applied_display_spec(
    final_monitor: &MonitorDescriptor,
    placement: DisplayPlacement,
) -> VirtualDisplaySpec {
    VirtualDisplaySpec {
        width: final_monitor.width,
        height: final_monitor.height,
        refresh_hz: final_monitor.refresh_hz,
        scale: final_monitor.scale.clamp(1, 3),
        orientation: if final_monitor.height > final_monitor.width {
            Orientation::Portrait
        } else {
            Orientation::Landscape
        },
        placement,
    }
}

/// Selects the best matching `DisplayModeCandidate` for `(target_width, target_height, target_refresh_hz)`.
///
/// Scoring hierarchy:
/// 1. Same orientation (portrait vs landscape) strongly preferred over flipped orientation.
/// 2. Exact `(width, height)` match prioritized; otherwise minimizes aspect-ratio distortion
///    and Manhattan pixel distance.
/// 3. Strongly prefers native unrotated (`DMDO_DEFAULT_RAW`) modes over rotated (`DMDO_90`/`180`/`270`)
///    modes when matching target width/height so DWM avoids slow rotation passes.
/// 4. Among equivalent geometry matches, prefers exact refresh rate match, then closest rate
///    (breaking ties in favor of `>= target_refresh_hz`).
pub fn choose_best_display_mode(
    modes: &[DisplayModeCandidate],
    target_width: u16,
    target_height: u16,
    target_refresh_hz: u16,
) -> Option<DisplayModeCandidate> {
    if modes.is_empty() || target_width == 0 || target_height == 0 {
        return None;
    }
    let want_portrait = target_height > target_width;
    let want_hz = normalize_refresh_hz(target_refresh_hz);
    let target_aspect = f64::from(target_width) / f64::from(target_height);

    modes
        .iter()
        .copied()
        .filter(|m| m.width >= 360 && m.height >= 360)
        .min_by_key(|m| {
            let is_portrait = m.height > m.width;
            let orientation_penalty: u64 = if is_portrait == want_portrait { 0 } else { 1 };
            let exact_res_penalty: u64 = if m.width == target_width && m.height == target_height {
                0
            } else {
                1
            };
            let cand_aspect = f64::from(m.width) / f64::from(m.height);
            let aspect_diff_milli = ((cand_aspect - target_aspect).abs() * 1000.0).round() as u64;
            let pixel_distance = u64::from(m.width.abs_diff(target_width))
                + u64::from(m.height.abs_diff(target_height));
            let native_unrotated_penalty: u64 = if m.orientation_raw == DMDO_DEFAULT_RAW {
                0
            } else {
                1
            };
            let hz_diff = u64::from(m.refresh_hz.abs_diff(want_hz));
            let hz_under_penalty: u64 = if m.refresh_hz < want_hz { 1 } else { 0 };
            let default_orient_tiebreak: u64 = u64::from(m.orientation_raw);

            (
                orientation_penalty,
                exact_res_penalty,
                aspect_diff_milli,
                pixel_distance,
                native_unrotated_penalty,
                hz_diff,
                hz_under_penalty,
                default_orient_tiebreak,
            )
        })
}

/// Desired Windows `DMDO_*` orientation constant for a target orientation when rotating a
/// landscape-native display mode into portrait (or returning to landscape).
pub fn desired_orientation_raw(
    chosen_mode: Option<DisplayModeCandidate>,
    target_orientation: Orientation,
) -> u32 {
    if let Some(m) = chosen_mode {
        let mode_is_portrait = m.height > m.width;
        let want_portrait = matches!(target_orientation, Orientation::Portrait);
        if mode_is_portrait == want_portrait {
            return m.orientation_raw;
        }
    }
    match target_orientation {
        Orientation::Landscape => DMDO_DEFAULT_RAW,
        Orientation::Portrait => DMDO_90_RAW,
    }
}

#[derive(Default)]
struct ManagerState {
    active_device: Option<String>,
    active_spec: Option<VirtualDisplaySpec>,
    active_driver: VddDriverKind,
    active_is_virtual: bool,
    simulated_only: bool,
    original_snapshot: Option<DisplaySnapshot>,
    #[cfg(windows)]
    original_devmode: Option<windows::Win32::Graphics::Gdi::DEVMODEW>,
}

/// Thread-safe Windows Virtual Display controller with automatic RAII restoration on `Drop`.
///
/// Uses a dedicated `op_lock` to serialize all Win32 display/DPI/snapshot transitions end-to-end
/// across `ChangeDisplaySettingsExW` and `DisplayConfigSetDeviceInfo` calls so concurrent
/// `ensure_display`, `set_placement`, and `restore_and_release` calls can never interleave or
/// strand mutated display geometry.
pub struct VirtualDisplayManager {
    allow_physical_resize: bool,
    op_lock: Mutex<()>,
    state: Mutex<ManagerState>,
}

impl Default for VirtualDisplayManager {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualDisplayManager {
    /// Creates a manager with primary physical monitor protection enabled (`allow_physical_resize = false`).
    pub fn new() -> Self {
        Self::with_allow_physical_resize(false)
    }

    /// Creates a manager with explicit control over whether physical monitor mutation is allowed
    /// when no virtual display driver is active.
    pub fn with_allow_physical_resize(allow_physical_resize: bool) -> Self {
        Self {
            allow_physical_resize,
            op_lock: Mutex::new(()),
            state: Mutex::new(ManagerState::default()),
        }
    }

    /// Returns whether explicit opt-in physical monitor resizing is permitted.
    pub fn allow_physical_resize(&self) -> bool {
        self.allow_physical_resize
    }

    /// Detects the highest-priority installed IddCx virtual display driver on the host.
    pub fn detected_driver(&self) -> VddDriverKind {
        detect_installed_vdd_driver()
    }

    /// Returns a copy of the saved pre-mutation display snapshot, if a display is currently managed.
    pub fn active_snapshot(&self) -> Option<DisplaySnapshot> {
        self.state
            .lock()
            .ok()
            .and_then(|g| g.original_snapshot.clone())
    }

    /// Returns the currently managed Win32 device name (e.g. `\\.\DISPLAY2`), if active.
    pub fn active_device_name(&self) -> Option<String> {
        self.state.lock().ok().and_then(|g| g.active_device.clone())
    }

    /// Ensures the Windows virtual display matches `spec` (resolution, orientation, refresh rate,
    /// placement, and DPI scale), snapshotting original settings before the first mutation.
    ///
    /// If no virtual display monitor is active and `allow_physical_resize == false`, leaves the
    /// user's physical display untouched and returns `VirtualDisplayResult::FallbackPhysical`.
    pub fn ensure_display(&self, spec: VirtualDisplaySpec) -> VirtualDisplayResult {
        let _op_guard = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_display_locked(spec.normalized())
    }

    fn ensure_display_locked(&self, norm: VirtualDisplaySpec) -> VirtualDisplayResult {
        #[cfg(windows)]
        {
            self.ensure_display_win32_locked(norm)
        }
        #[cfg(not(windows))]
        {
            let monitors = enumerate_monitors();
            self.ensure_display_simulated_locked(norm, &monitors, &[], || {})
        }
    }

    /// Updates the placement (`Corner`, `Right`, `Left`) of an already active managed display.
    pub fn set_placement(&self, placement: DisplayPlacement) -> Option<VirtualDisplayResult> {
        let _op_guard = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        let next_spec = {
            let guard = self.state.lock().ok()?;
            let mut spec = guard.active_spec?;
            spec.placement = placement;
            spec
        };
        Some(self.ensure_display_locked(next_spec.normalized()))
    }

    /// Pure-Rust simulation of `ensure_display` using caller-supplied monitors and modes.
    ///
    /// Exercises the exact driver detection, physical-display protection, snapshot retention,
    /// mode selection, and placement geometry logic without invoking Win32 APIs.
    pub fn ensure_display_simulated(
        &self,
        spec: VirtualDisplaySpec,
        monitors: &[MonitorDescriptor],
        available_modes: &[DisplayModeCandidate],
    ) -> VirtualDisplayResult {
        let _op_guard = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_display_simulated_locked(spec.normalized(), monitors, available_modes, || {})
    }

    #[cfg(test)]
    fn ensure_display_simulated_with_hook<F: FnOnce()>(
        &self,
        spec: VirtualDisplaySpec,
        monitors: &[MonitorDescriptor],
        available_modes: &[DisplayModeCandidate],
        on_win32_apply: F,
    ) -> VirtualDisplayResult {
        let _op_guard = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_display_simulated_locked(
            spec.normalized(),
            monitors,
            available_modes,
            on_win32_apply,
        )
    }

    fn ensure_display_simulated_locked<F: FnOnce()>(
        &self,
        norm: VirtualDisplaySpec,
        monitors: &[MonitorDescriptor],
        available_modes: &[DisplayModeCandidate],
        on_win32_apply: F,
    ) -> VirtualDisplayResult {
        let driver = detect_driver_kind_from_monitors(monitors);
        let primary = find_primary_monitor(monitors);
        let virtual_mon = monitors.iter().find(|m| m.is_virtual).cloned();

        let (target, is_virtual) = match virtual_mon {
            Some(vm) => (vm, true),
            None if self.allow_physical_resize => match primary.clone() {
                Some(pm) => (pm, false),
                None => {
                    return VirtualDisplayResult::FallbackPhysical {
                        driver_detected: driver,
                        monitor: None,
                        reason: "no active display monitors found".to_string(),
                    };
                }
            },
            None => {
                return VirtualDisplayResult::FallbackPhysical {
                    driver_detected: driver,
                    monitor: primary,
                    reason: if driver.is_available() {
                        format!(
                            "{} detected, but no virtual monitor is currently active",
                            driver.display_name()
                        )
                    } else {
                        format!(
                            "no Windows virtual display driver installed (install SudoVDA or MTT VDD: {VDD_GUIDE_URL})"
                        )
                    },
                };
            }
        };

        let chosen =
            choose_best_display_mode(available_modes, norm.width, norm.height, norm.refresh_hz);
        let (applied_w, applied_h, applied_hz) = match chosen {
            Some(m) => {
                let want_portrait = matches!(norm.orientation, Orientation::Portrait);
                let mode_is_portrait = m.height > m.width;
                if mode_is_portrait == want_portrait {
                    (m.width, m.height, m.refresh_hz)
                } else {
                    (m.height, m.width, m.refresh_hz)
                }
            }
            None => (norm.width, norm.height, norm.refresh_hz),
        };

        let main_bounds = primary
            .as_ref()
            .map(|p| (p.left, p.top, i32::from(p.width), i32::from(p.height)))
            .unwrap_or((0, 0, 1920, 1080));
        let (pos_x, pos_y) = if is_virtual {
            compute_virtual_placement_origin(main_bounds, applied_w, applied_h, norm.placement)
        } else {
            (target.left, target.top)
        };

        let applied_spec = VirtualDisplaySpec {
            width: applied_w,
            height: applied_h,
            refresh_hz: applied_hz,
            scale: norm.scale,
            orientation: if applied_h > applied_w {
                Orientation::Portrait
            } else {
                Orientation::Landscape
            },
            placement: norm.placement,
        };

        on_win32_apply();

        if let Ok(mut guard) = self.state.lock() {
            if guard.original_snapshot.is_none() {
                guard.original_snapshot = Some(DisplaySnapshot {
                    device_name: target.device_name.clone(),
                    width: u32::from(target.width),
                    height: u32::from(target.height),
                    refresh_hz: u32::from(target.refresh_hz),
                    pos_x: target.left,
                    pos_y: target.top,
                    orientation_raw: if target.height > target.width {
                        DMDO_90_RAW
                    } else {
                        DMDO_DEFAULT_RAW
                    },
                    dpi_scale_rel: None,
                    pending_mode_restore: true,
                    pending_dpi_restore: false,
                });
            }
            guard.active_device = Some(target.device_name.clone());
            guard.active_spec = Some(applied_spec);
            guard.active_driver = driver;
            guard.active_is_virtual = is_virtual;
            guard.simulated_only = true;
        }

        let updated_monitor = MonitorDescriptor {
            left: pos_x,
            top: pos_y,
            width: applied_w,
            height: applied_h,
            scale: applied_spec.scale,
            refresh_hz: applied_hz,
            ..target
        };

        if is_virtual {
            VirtualDisplayResult::VirtualActive(ActiveVirtualDisplay {
                driver: if driver.is_available() {
                    driver
                } else {
                    VddDriverKind::GenericIdd
                },
                monitor: updated_monitor,
                applied_spec,
                dpi_applied: true,
            })
        } else {
            VirtualDisplayResult::PhysicalConfigured {
                monitor: updated_monitor,
                applied_spec,
                dpi_applied: true,
            }
        }
    }

    /// Restores the original display mode, position, orientation, and DPI scale (if mutated)
    /// and clears active session state. Returns `true` only when restoration completely succeeds;
    /// on partial or failed restore, retains un-restored snapshot entries both in memory and on
    /// disk so subsequent calls or next startup can retry cleanly.
    pub fn restore_and_release(&self) -> bool {
        let recovery_path =
            config::vdd_recovery_snapshot_path(crate::service::is_running_as_system());
        self.restore_and_release_detailed_at(&recovery_path)
            == Some(SnapshotRestoreStatus::Complete)
    }

    /// Detailed variant of [`restore_and_release`] distinguishing `None` (nothing to restore),
    /// `Complete`, `Partial`, and `Failed`.
    pub fn restore_and_release_detailed_at(
        &self,
        recovery_path: &Path,
    ) -> Option<SnapshotRestoreStatus> {
        let _op_guard = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(mut guard) = self.state.lock() else {
            return None;
        };
        let snapshot = guard.original_snapshot.take();
        let simulated = guard.simulated_only;
        #[cfg(windows)]
        let saved_devmode = guard.original_devmode.take();

        guard.active_device = None;
        guard.active_spec = None;
        guard.active_driver = VddDriverKind::None;
        guard.active_is_virtual = false;
        guard.simulated_only = false;
        drop(guard);

        let snap = snapshot?;

        if simulated {
            return Some(SnapshotRestoreStatus::Complete);
        }

        #[cfg(windows)]
        let attempt = {
            let dm_ref = saved_devmode.as_ref();
            execute_snapshot_restore_at(
                recovery_path,
                &snap,
                |s| {
                    if let Some(dm) = dm_ref {
                        windows_impl::restore_devmode_win32(&s.device_name, dm)
                    } else if s.width >= 360
                        && s.height >= 360
                        && let (Ok(w), Ok(h), Ok(hz)) = (
                            u16::try_from(s.width),
                            u16::try_from(s.height),
                            u16::try_from(s.refresh_hz.clamp(24, 480)),
                        )
                    {
                        windows_impl::apply_devmode_win32(
                            &s.device_name,
                            w,
                            h,
                            hz,
                            s.pos_x,
                            s.pos_y,
                            s.orientation_raw,
                        )
                    } else {
                        Err(-2)
                    }
                },
                |s, orig_dpi_rel| {
                    windows_impl::set_dpi_scale_rel_win32(&s.device_name, orig_dpi_rel)
                },
            )
        };

        #[cfg(not(windows))]
        let attempt = {
            let _ = (recovery_path, &snap);
            SnapshotRestoreAttempt {
                status: SnapshotRestoreStatus::Complete,
                remaining: None,
            }
        };

        match attempt.status {
            SnapshotRestoreStatus::Complete => {
                #[cfg(windows)]
                info!(
                    "Restored Windows display '{}' to {}x{}@{}Hz at ({}, {})",
                    snap.device_name,
                    snap.width,
                    snap.height,
                    snap.refresh_hz,
                    snap.pos_x,
                    snap.pos_y
                );
            }
            SnapshotRestoreStatus::Partial {
                mode_restored,
                dpi_restored,
            } => {
                warn!(
                    "Partially restored Windows display '{}' (mode_restored={mode_restored}, dpi_restored={dpi_restored}); keeping pending recovery snapshot for retry",
                    snap.device_name
                );
                if let Some(rem) = attempt.remaining
                    && let Ok(mut guard) = self.state.lock()
                {
                    #[cfg(windows)]
                    if rem.needs_mode_restore() {
                        guard.original_devmode = saved_devmode;
                    }
                    guard.original_snapshot = Some(rem);
                }
            }
            SnapshotRestoreStatus::Failed => {
                warn!(
                    "Failed to restore Windows display '{}'; keeping recovery snapshot intact for retry",
                    snap.device_name
                );
                if let Some(rem) = attempt.remaining
                    && let Ok(mut guard) = self.state.lock()
                {
                    #[cfg(windows)]
                    if rem.needs_mode_restore() {
                        guard.original_devmode = saved_devmode;
                    }
                    guard.original_snapshot = Some(rem);
                }
            }
        }

        Some(attempt.status)
    }

    #[cfg(test)]
    fn restore_and_release_with_ops<FMode, FDpi>(
        &self,
        recovery_path: &Path,
        restore_mode: FMode,
        restore_dpi: FDpi,
    ) -> Option<SnapshotRestoreStatus>
    where
        FMode: FnOnce(&DisplaySnapshot) -> Result<(), i32>,
        FDpi: FnOnce(&DisplaySnapshot, i32) -> bool,
    {
        let _op_guard = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(mut guard) = self.state.lock() else {
            return None;
        };
        let snapshot = guard.original_snapshot.take()?;
        guard.active_device = None;
        guard.active_spec = None;
        guard.active_driver = VddDriverKind::None;
        guard.active_is_virtual = false;
        guard.simulated_only = false;
        drop(guard);

        let attempt =
            execute_snapshot_restore_at(recovery_path, &snapshot, restore_mode, restore_dpi);
        if let Some(rem) = attempt.remaining
            && let Ok(mut guard) = self.state.lock()
        {
            guard.original_snapshot = Some(rem);
        }
        Some(attempt.status)
    }

    #[cfg(windows)]
    fn ensure_display_win32_locked(&self, norm: VirtualDisplaySpec) -> VirtualDisplayResult {
        let monitors = enumerate_monitors();
        let driver = detect_installed_vdd_driver();
        let primary = find_primary_monitor(&monitors);
        let virtual_mon = monitors.iter().find(|m| m.is_virtual).cloned();

        let (target, is_virtual) = match virtual_mon {
            Some(vm) => (vm, true),
            None if self.allow_physical_resize => match primary.clone() {
                Some(pm) => (pm, false),
                None => {
                    return VirtualDisplayResult::FallbackPhysical {
                        driver_detected: driver,
                        monitor: None,
                        reason: "no active display monitors found".to_string(),
                    };
                }
            },
            None => {
                return VirtualDisplayResult::FallbackPhysical {
                    driver_detected: driver,
                    monitor: primary,
                    reason: if driver.is_available() {
                        format!(
                            "{} detected, but no virtual monitor is currently attached",
                            driver.display_name()
                        )
                    } else {
                        format!("no Windows virtual display driver installed (see {VDD_GUIDE_URL})")
                    },
                };
            }
        };

        // Snapshot original DEVMODEW & DPI scale before the first mutation of this target,
        // and persist to disk for crash/power-loss recovery on next boot.
        // If a prior un-restored recovery snapshot for the SAME device already exists on disk or
        // in memory (e.g. previous restore failed while monitor was detached), preserve that true
        // pre-session baseline rather than overwriting it with a stuck session resolution.
        {
            let recovery_path =
                config::vdd_recovery_snapshot_path(crate::service::is_running_as_system());
            if let Ok(mut guard) = self.state.lock() {
                if let Some(ref mut existing) = guard.original_snapshot {
                    if existing
                        .device_name
                        .eq_ignore_ascii_case(&target.device_name)
                    {
                        existing.pending_mode_restore = true;
                        existing.pending_dpi_restore = existing.dpi_scale_rel.is_some();
                        let _ = save_recovery_snapshot_to(&recovery_path, existing);
                    }
                } else if let Some(mut persisted) = load_recovery_snapshot_from(&recovery_path)
                    && persisted
                        .device_name
                        .eq_ignore_ascii_case(&target.device_name)
                    && persisted.has_pending_restore()
                {
                    persisted.pending_mode_restore = true;
                    persisted.pending_dpi_restore = persisted.dpi_scale_rel.is_some();
                    let _ = save_recovery_snapshot_to(&recovery_path, &persisted);
                    guard.original_snapshot = Some(persisted);
                } else if let Some((orig_dm, mut orig_snap)) =
                    windows_impl::snapshot_devmode_win32(&target.device_name)
                {
                    orig_snap.dpi_scale_rel =
                        windows_impl::get_dpi_scale_info_win32(&target.device_name)
                            .map(|(_, cur, _)| cur);
                    orig_snap.pending_mode_restore = true;
                    orig_snap.pending_dpi_restore = orig_snap.dpi_scale_rel.is_some();
                    if let Err(err) = save_recovery_snapshot_to(&recovery_path, &orig_snap) {
                        warn!(
                            "Failed to persist VDD crash-recovery snapshot to {}: {err:#}",
                            recovery_path.display()
                        );
                    }
                    guard.original_devmode = Some(orig_dm);
                    guard.original_snapshot = Some(orig_snap);
                }
            }
        }

        let modes = windows_impl::enumerate_modes_win32(&target.device_name);
        let chosen = choose_best_display_mode(&modes, norm.width, norm.height, norm.refresh_hz);
        let (req_w, req_h, req_hz, req_orient) = match chosen {
            Some(m) => {
                let want_portrait = matches!(norm.orientation, Orientation::Portrait);
                let mode_is_portrait = m.height > m.width;
                let (w, h) = if mode_is_portrait == want_portrait {
                    (m.width, m.height)
                } else {
                    (m.height, m.width)
                };
                let orient = desired_orientation_raw(Some(m), norm.orientation);
                (w, h, m.refresh_hz, orient)
            }
            None => (
                norm.width,
                norm.height,
                norm.refresh_hz,
                desired_orientation_raw(None, norm.orientation),
            ),
        };

        let main_bounds = primary
            .as_ref()
            .map(|p| (p.left, p.top, i32::from(p.width), i32::from(p.height)))
            .unwrap_or((0, 0, 1920, 1080));
        let (pos_x, pos_y) = if is_virtual {
            compute_virtual_placement_origin(main_bounds, req_w, req_h, norm.placement)
        } else {
            (target.left, target.top)
        };

        let mut mode_applied = windows_impl::apply_devmode_win32(
            &target.device_name,
            req_w,
            req_h,
            req_hz,
            pos_x,
            pos_y,
            req_orient,
        );

        // If pure diagonal corner placement (main_right, main_bottom) is rejected by a strict
        // Win32 GDI topology validator, retry with non-overlapping 1px bottom-right contact.
        if mode_applied.is_err() && is_virtual && matches!(norm.placement, DisplayPlacement::Corner)
        {
            mode_applied = windows_impl::apply_devmode_win32(
                &target.device_name,
                req_w,
                req_h,
                req_hz,
                pos_x.saturating_sub(1),
                pos_y,
                req_orient,
            );
        }

        if let Err(code) = mode_applied {
            warn!(
                "ChangeDisplaySettingsExW failed for '{}' ({}x{}@{}Hz, orient={}, code={code}); keeping live monitor mode",
                target.device_name, req_w, req_h, req_hz, req_orient
            );
        }

        // Apply per-monitor DPI scaling via CCD `DisplayConfigSetDeviceInfo` (best-effort).
        let dpi_applied = windows_impl::apply_dpi_scale_win32(&target.device_name, norm.scale);

        // Re-read actual live monitor state after applying changes.
        let live_monitors = enumerate_monitors();
        let final_monitor = live_monitors
            .into_iter()
            .find(|m| m.device_name.eq_ignore_ascii_case(&target.device_name))
            .unwrap_or(MonitorDescriptor {
                left: pos_x,
                top: pos_y,
                width: req_w,
                height: req_h,
                refresh_hz: req_hz,
                ..target
            });

        // Always report the actual OS monitor DPI readback (`final_monitor.scale`), never lying
        // with `norm.scale` when CCD clamped `desired_rel` to `max_scale_rel`.
        let applied_spec = build_applied_display_spec(&final_monitor, norm.placement);

        if let Ok(mut guard) = self.state.lock() {
            guard.active_device = Some(final_monitor.device_name.clone());
            guard.active_spec = Some(applied_spec);
            guard.active_driver = driver;
            guard.active_is_virtual = is_virtual;
            guard.simulated_only = false;
        }

        info!(
            "Configured Windows {} display '{}' ({:?}) -> {}x{}@{}Hz at ({}, {}) scale={}x (dpi_applied={})",
            if is_virtual { "virtual" } else { "physical" },
            final_monitor.device_name,
            driver,
            final_monitor.width,
            final_monitor.height,
            final_monitor.refresh_hz,
            final_monitor.left,
            final_monitor.top,
            applied_spec.scale,
            dpi_applied,
        );

        if is_virtual {
            VirtualDisplayResult::VirtualActive(ActiveVirtualDisplay {
                driver: if driver.is_available() {
                    driver
                } else {
                    VddDriverKind::GenericIdd
                },
                monitor: final_monitor,
                applied_spec,
                dpi_applied,
            })
        } else {
            VirtualDisplayResult::PhysicalConfigured {
                monitor: final_monitor,
                applied_spec,
                dpi_applied,
            }
        }
    }
}

impl Drop for VirtualDisplayManager {
    fn drop(&mut self) {
        let _ = self.restore_and_release();
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{
        DISPLAY_CLASS_REGISTRY_SUBKEY, DisplayModeCandidate, DisplaySnapshot,
        SUDOVDA_REGISTRY_SUBKEY, VddDriverKind, compute_relative_dpi_scale_step,
        detect_driver_kind,
    };
    use tracing::warn;
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
        DISPLAYCONFIG_DEVICE_INFO_TYPE, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo,
        GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
    };
    use windows::Win32::Foundation::{ERROR_SUCCESS, LUID, POINTL};
    use windows::Win32::Graphics::Gdi::{
        CDS_NORESET, CDS_TYPE, CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW,
        DEVMODE_DISPLAY_ORIENTATION, DEVMODEW, DISP_CHANGE_SUCCESSFUL, DISPLAY_DEVICEW,
        DM_DISPLAYFREQUENCY, DM_DISPLAYORIENTATION, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION,
        EDS_ROTATEDMODE, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS,
        ENUM_DISPLAY_SETTINGS_MODE, EnumDisplayDevicesW, EnumDisplaySettingsExW,
    };
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, RRF_RT_REG_SZ, RegCloseKey,
        RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
    };
    use windows_core::{PCWSTR, PWSTR};

    /// Undocumented Windows CCD device info type for querying per-monitor DPI scaling.
    const DISPLAYCONFIG_DEVICE_INFO_GET_DPI_SCALE: DISPLAYCONFIG_DEVICE_INFO_TYPE =
        DISPLAYCONFIG_DEVICE_INFO_TYPE(-3);
    /// Undocumented Windows CCD device info type for setting per-monitor DPI scaling.
    const DISPLAYCONFIG_DEVICE_INFO_SET_DPI_SCALE: DISPLAYCONFIG_DEVICE_INFO_TYPE =
        DISPLAYCONFIG_DEVICE_INFO_TYPE(-4);

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct DisplayConfigSourceDpiScaleGet {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        min_scale_rel: i32,
        cur_scale_rel: i32,
        max_scale_rel: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct DisplayConfigSourceDpiScaleSet {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        scale_rel: i32,
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn utf16_z_to_string(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    /// Checks whether `HKLM\SOFTWARE\SudoMaker\SudoVDA` exists on the machine.
    pub fn has_sudovda_registry_key() -> bool {
        let subkey = to_wide_null(SUDOVDA_REGISTRY_SUBKEY);
        let mut hkey = HKEY::default();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR::from_raw(subkey.as_ptr()),
                Some(0),
                KEY_READ | KEY_WOW64_64KEY,
                &mut hkey,
            )
        };
        if status == ERROR_SUCCESS {
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            return true;
        }
        false
    }

    fn read_reg_sz(hkey: HKEY, value_name: &str) -> String {
        let val_w = to_wide_null(value_name);
        let mut buf = [0u16; 256];
        let mut bytes = (buf.len() * std::mem::size_of::<u16>()) as u32;
        let status = unsafe {
            RegGetValueW(
                hkey,
                PCWSTR::null(),
                PCWSTR::from_raw(val_w.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        if status == ERROR_SUCCESS {
            utf16_z_to_string(&buf)
        } else {
            String::new()
        }
    }

    /// Scans `HKLM\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-...}` subkeys so installed
    /// IddCx virtual display drivers (MTT VDD, SudoVDA, Parsec VDD, IddSampleDriver) are detected
    /// reliably even inside RDP sessions or while the virtual monitor output is detached.
    pub fn detect_driver_from_display_class_registry_win32() -> VddDriverKind {
        let subkey = to_wide_null(DISPLAY_CLASS_REGISTRY_SUBKEY);
        let mut class_key = HKEY::default();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR::from_raw(subkey.as_ptr()),
                Some(0),
                KEY_READ | KEY_WOW64_64KEY,
                &mut class_key,
            )
        };
        if status != ERROR_SUCCESS {
            return VddDriverKind::None;
        }

        let mut best = VddDriverKind::None;
        let mut idx = 0u32;
        while idx < 128 {
            let mut name_buf = [0u16; 64];
            let mut name_len = name_buf.len() as u32;
            let enum_rc = unsafe {
                RegEnumKeyExW(
                    class_key,
                    idx,
                    Some(PWSTR::from_raw(name_buf.as_mut_ptr())),
                    &mut name_len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if enum_rc != ERROR_SUCCESS {
                break;
            }
            idx += 1;

            let mut dev_key = HKEY::default();
            let open_rc = unsafe {
                RegOpenKeyExW(
                    class_key,
                    PCWSTR::from_raw(name_buf.as_ptr()),
                    Some(0),
                    KEY_READ | KEY_WOW64_64KEY,
                    &mut dev_key,
                )
            };
            if open_rc != ERROR_SUCCESS {
                continue;
            }
            let desc = read_reg_sz(dev_key, "DriverDesc");
            let provider = read_reg_sz(dev_key, "ProviderName");
            let matching_id = read_reg_sz(dev_key, "MatchingDeviceId");
            unsafe {
                let _ = RegCloseKey(dev_key);
            }
            if desc.is_empty() && matching_id.is_empty() {
                continue;
            }
            let adapter_text = format!("{desc} {provider}");
            let kind = detect_driver_kind(&adapter_text, &matching_id);
            if kind.priority() > best.priority() {
                best = kind;
            }
        }

        unsafe {
            let _ = RegCloseKey(class_key);
        }
        best
    }

    /// Scans all Win32 display adapters (including inactive/detached ones) to classify installed VDDs.
    pub fn detect_driver_from_all_adapters_win32() -> VddDriverKind {
        let mut best = VddDriverKind::None;
        let mut idx = 0u32;
        while idx < 128 {
            let mut dd = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            let ok = unsafe { EnumDisplayDevicesW(PCWSTR::null(), idx, &mut dd, 0).as_bool() };
            if !ok {
                break;
            }
            idx += 1;

            let adapter_str = utf16_z_to_string(&dd.DeviceString);
            let device_id = utf16_z_to_string(&dd.DeviceID);
            let k1 = detect_driver_kind(&adapter_str, &device_id);
            if k1.priority() > best.priority() {
                best = k1;
            }

            let mut mon_dd = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            if unsafe {
                EnumDisplayDevicesW(PCWSTR::from_raw(dd.DeviceName.as_ptr()), 0, &mut mon_dd, 0)
                    .as_bool()
            } {
                let mon_str = utf16_z_to_string(&mon_dd.DeviceString);
                let mon_id = utf16_z_to_string(&mon_dd.DeviceID);
                let k2 = detect_driver_kind(&mon_str, &mon_id);
                if k2.priority() > best.priority() {
                    best = k2;
                }
            }
        }
        best
    }

    /// Snapshots the live `DEVMODEW` of `device_name` before mutating it.
    pub fn snapshot_devmode_win32(device_name: &str) -> Option<(DEVMODEW, DisplaySnapshot)> {
        let dev_w = to_wide_null(device_name);
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let ok = unsafe {
            EnumDisplaySettingsExW(
                PCWSTR::from_raw(dev_w.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut dm,
                ENUM_DISPLAY_SETTINGS_FLAGS(0),
            )
            .as_bool()
        };
        if !ok {
            return None;
        }
        let pos = unsafe { dm.Anonymous1.Anonymous2.dmPosition };
        let orient = unsafe { dm.Anonymous1.Anonymous2.dmDisplayOrientation.0 };
        let snap = DisplaySnapshot {
            device_name: device_name.to_string(),
            width: dm.dmPelsWidth,
            height: dm.dmPelsHeight,
            refresh_hz: dm.dmDisplayFrequency,
            pos_x: pos.x,
            pos_y: pos.y,
            orientation_raw: orient,
            dpi_scale_rel: None,
            pending_mode_restore: true,
            pending_dpi_restore: false,
        };
        Some((dm, snap))
    }

    /// Enumerates all supported modes (including rotated portrait modes) for `device_name`.
    pub fn enumerate_modes_win32(device_name: &str) -> Vec<DisplayModeCandidate> {
        let dev_w = to_wide_null(device_name);
        let mut out = Vec::new();
        let mut idx = 0u32;
        while idx < 4096 {
            let mut dm = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let ok = unsafe {
                EnumDisplaySettingsExW(
                    PCWSTR::from_raw(dev_w.as_ptr()),
                    ENUM_DISPLAY_SETTINGS_MODE(idx),
                    &mut dm,
                    EDS_ROTATEDMODE,
                )
                .as_bool()
            };
            if !ok {
                break;
            }
            idx += 1;

            if dm.dmBitsPerPel < 16 || dm.dmPelsWidth < 360 || dm.dmPelsHeight < 360 {
                continue;
            }
            if dm.dmPelsWidth > u32::from(u16::MAX) || dm.dmPelsHeight > u32::from(u16::MAX) {
                continue;
            }
            let hz = if (24..=480).contains(&dm.dmDisplayFrequency) {
                dm.dmDisplayFrequency as u16
            } else {
                60
            };
            let orient = unsafe { dm.Anonymous1.Anonymous2.dmDisplayOrientation.0 };
            out.push(DisplayModeCandidate {
                width: dm.dmPelsWidth as u16,
                height: dm.dmPelsHeight as u16,
                refresh_hz: hz,
                orientation_raw: orient,
            });
        }
        out
    }

    /// Applies resolution, refresh rate, position, and orientation atomically to `device_name`.
    pub fn apply_devmode_win32(
        device_name: &str,
        width: u16,
        height: u16,
        refresh_hz: u16,
        pos_x: i32,
        pos_y: i32,
        orientation_raw: u32,
    ) -> Result<(), i32> {
        let dev_w = to_wide_null(device_name);
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let ok = unsafe {
            EnumDisplaySettingsExW(
                PCWSTR::from_raw(dev_w.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut dm,
                ENUM_DISPLAY_SETTINGS_FLAGS(0),
            )
            .as_bool()
        };
        if !ok {
            return Err(-1);
        }

        dm.dmPelsWidth = u32::from(width);
        dm.dmPelsHeight = u32::from(height);
        dm.dmDisplayFrequency = u32::from(refresh_hz);
        dm.Anonymous1.Anonymous2.dmPosition = POINTL { x: pos_x, y: pos_y };
        dm.Anonymous1.Anonymous2.dmDisplayOrientation =
            DEVMODE_DISPLAY_ORIENTATION(orientation_raw);
        dm.dmFields = DM_PELSWIDTH
            | DM_PELSHEIGHT
            | DM_DISPLAYFREQUENCY
            | DM_POSITION
            | DM_DISPLAYORIENTATION;

        // 1. Try dynamic mode-set FIRST (without CDS_UPDATEREGISTRY) to avoid full Explorer/Shell
        //    registry reload stalls on every portrait <-> landscape rotation.
        let dyn_staged = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR::from_raw(dev_w.as_ptr()),
                Some(&raw const dm),
                None,
                CDS_NORESET,
                None,
            )
        };
        if dyn_staged == DISP_CHANGE_SUCCESSFUL {
            let dyn_committed =
                unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
            if dyn_committed == DISP_CHANGE_SUCCESSFUL {
                return Ok(());
            }
        }

        // Direct dynamic mode-set (CDS_TYPE(0) without registry write) in case the driver/OS
        // rejects standalone CDS_NORESET without CDS_UPDATEREGISTRY.
        let dyn_direct = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR::from_raw(dev_w.as_ptr()),
                Some(&raw const dm),
                None,
                CDS_TYPE(0),
                None,
            )
        };
        if dyn_direct == DISP_CHANGE_SUCCESSFUL {
            return Ok(());
        }

        // 2. Fallback to registry-backed staged commit if dynamic mode-set fails.
        let staged = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR::from_raw(dev_w.as_ptr()),
                Some(&raw const dm),
                None,
                CDS_UPDATEREGISTRY | CDS_NORESET,
                None,
            )
        };
        if staged != DISP_CHANGE_SUCCESSFUL {
            return Err(staged.0);
        }

        let committed =
            unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
        if committed != DISP_CHANGE_SUCCESSFUL {
            return Err(committed.0);
        }
        Ok(())
    }

    /// Restores a previously snapshotted `DEVMODEW` atomically.
    pub fn restore_devmode_win32(device_name: &str, saved: &DEVMODEW) -> Result<(), i32> {
        let dev_w = to_wide_null(device_name);
        let mut dm = *saved;
        dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        dm.dmFields = DM_PELSWIDTH
            | DM_PELSHEIGHT
            | DM_DISPLAYFREQUENCY
            | DM_POSITION
            | DM_DISPLAYORIENTATION;

        let staged = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR::from_raw(dev_w.as_ptr()),
                Some(&raw const dm),
                None,
                CDS_UPDATEREGISTRY | CDS_NORESET,
                None,
            )
        };
        if staged != DISP_CHANGE_SUCCESSFUL {
            return Err(staged.0);
        }

        let committed =
            unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
        if committed != DISP_CHANGE_SUCCESSFUL {
            return Err(committed.0);
        }
        Ok(())
    }

    /// Finds the CCD `(adapter_id, source_id)` matching a Win32 GDI device name (`\\.\DISPLAYx`).
    fn find_ccd_source_for_device(device_name: &str) -> Option<(LUID, u32)> {
        let mut path_count = 0u32;
        let mut mode_count = 0u32;
        let sz_err = unsafe {
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
        };
        if sz_err != ERROR_SUCCESS || path_count == 0 {
            return None;
        }

        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        let q_err = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            )
        };
        if q_err != ERROR_SUCCESS {
            return None;
        }
        paths.truncate(path_count as usize);

        for path in &paths {
            let mut src_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                ..Default::default()
            };
            let rc = unsafe {
                DisplayConfigGetDeviceInfo(
                    (&raw mut src_name).cast::<DISPLAYCONFIG_DEVICE_INFO_HEADER>(),
                )
            };
            if rc == ERROR_SUCCESS.0 as i32 {
                let gdi_name = utf16_z_to_string(&src_name.viewGdiDeviceName);
                if gdi_name.eq_ignore_ascii_case(device_name) {
                    return Some((path.sourceInfo.adapterId, path.sourceInfo.id));
                }
            }
        }
        None
    }

    /// Queries `(min_scale_rel, cur_scale_rel, max_scale_rel)` for `device_name` via CCD.
    pub fn get_dpi_scale_info_win32(device_name: &str) -> Option<(i32, i32, i32)> {
        let (adapter_id, source_id) = find_ccd_source_for_device(device_name)?;
        let mut pkt = DisplayConfigSourceDpiScaleGet {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_DPI_SCALE,
                size: std::mem::size_of::<DisplayConfigSourceDpiScaleGet>() as u32,
                adapterId: adapter_id,
                id: source_id,
            },
            min_scale_rel: 0,
            cur_scale_rel: 0,
            max_scale_rel: 0,
        };
        let rc = unsafe {
            DisplayConfigGetDeviceInfo((&raw mut pkt).cast::<DISPLAYCONFIG_DEVICE_INFO_HEADER>())
        };
        if rc == ERROR_SUCCESS.0 as i32 {
            Some((pkt.min_scale_rel, pkt.cur_scale_rel, pkt.max_scale_rel))
        } else {
            None
        }
    }

    /// Sets an exact relative DPI scale step (`scaleRel`) for `device_name` via CCD.
    pub fn set_dpi_scale_rel_win32(device_name: &str, scale_rel: i32) -> bool {
        let Some((adapter_id, source_id)) = find_ccd_source_for_device(device_name) else {
            return false;
        };
        let pkt = DisplayConfigSourceDpiScaleSet {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_SET_DPI_SCALE,
                size: std::mem::size_of::<DisplayConfigSourceDpiScaleSet>() as u32,
                adapterId: adapter_id,
                id: source_id,
            },
            scale_rel,
        };
        let rc = unsafe {
            DisplayConfigSetDeviceInfo((&raw const pkt).cast::<DISPLAYCONFIG_DEVICE_INFO_HEADER>())
        };
        rc == ERROR_SUCCESS.0 as i32
    }

    /// Applies requested `scale` (`1` = 100%, `2` = 200%, `3` = 300%) to `device_name` via CCD.
    /// Fails gracefully (logs a warning and returns `false`) if unsupported on this Windows build.
    pub fn apply_dpi_scale_win32(device_name: &str, target_scale: u8) -> bool {
        let Some((min_rel, cur_rel, max_rel)) = get_dpi_scale_info_win32(device_name) else {
            return false;
        };
        let desired_rel = compute_relative_dpi_scale_step(target_scale, min_rel, max_rel);
        if desired_rel == cur_rel {
            return true;
        }
        let ok = set_dpi_scale_rel_win32(device_name, desired_rel);
        if !ok {
            warn!(
                "DisplayConfigSetDeviceInfo(SET_DPI_SCALE={desired_rel}) unsupported or rejected for '{device_name}'"
            );
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn physical_monitor() -> MonitorDescriptor {
        MonitorDescriptor {
            device_name: r"\\.\DISPLAY1".to_string(),
            adapter_string: "NVIDIA GeForce RTX 4080".to_string(),
            is_primary: true,
            is_virtual: false,
            left: 0,
            top: 0,
            width: 3840,
            height: 2160,
            scale: 2,
            refresh_hz: 144,
        }
    }

    fn virtual_monitor() -> MonitorDescriptor {
        MonitorDescriptor {
            device_name: r"\\.\DISPLAY2".to_string(),
            adapter_string: "SudoMaker Virtual Display Adapter".to_string(),
            is_primary: false,
            is_virtual: true,
            left: 3840,
            top: 0,
            width: 1920,
            height: 1080,
            scale: 1,
            refresh_hz: 60,
        }
    }

    #[test]
    fn classifies_all_known_iddcx_drivers() {
        assert_eq!(
            detect_driver_kind("SudoMaker Virtual Display Adapter", r"ROOT\SudoVDA"),
            VddDriverKind::SudoVda
        );
        assert_eq!(
            detect_driver_kind("Apollo Virtual Display", r"ROOT\DISPLAY\0002"),
            VddDriverKind::SudoVda
        );
        assert_eq!(
            detect_driver_kind("Virtual Display Driver", r"ROOT\MttVDD"),
            VddDriverKind::MttVdd
        );
        assert_eq!(
            detect_driver_kind("Virtual Display Driver MikeTheTech", r"Root\MttVDD"),
            VddDriverKind::MttVdd
        );
        assert_eq!(
            detect_driver_kind("Parsec Virtual Display Adapter", r"ROOT\DISPLAY\0001"),
            VddDriverKind::ParsecVdd
        );
        assert_eq!(
            detect_driver_kind("Indirect Display Device", "IddSampleDriver"),
            VddDriverKind::GenericIdd
        );
        assert_eq!(
            detect_driver_kind("AMD Radeon RX 7900 XTX", r"PCI\VEN_1002"),
            VddDriverKind::None
        );
    }

    #[test]
    fn placement_origin_matches_macos_corner_right_and_left() {
        let main = (0, 0, 2560, 1440);
        // Corner: diagonal anti-drift at (main.right, main.bottom)
        assert_eq!(
            compute_virtual_placement_origin(main, 1260, 2800, DisplayPlacement::Corner),
            (2560, 1440)
        );
        // Right: flush right edge (main.right, main.top)
        assert_eq!(
            compute_virtual_placement_origin(main, 1260, 2800, DisplayPlacement::Right),
            (2560, 0)
        );
        // Left: flush left edge (main.left - virt_w, main.top)
        assert_eq!(
            compute_virtual_placement_origin(main, 1260, 2800, DisplayPlacement::Left),
            (-1260, 0)
        );

        // Non-zero main display origin (e.g., secondary monitor to the left in negative space)
        let shifted_main = (1920, 100, 1920, 1080);
        assert_eq!(
            compute_virtual_placement_origin(shifted_main, 1200, 800, DisplayPlacement::Left),
            (720, 100)
        );
        assert_eq!(
            compute_virtual_placement_origin(shifted_main, 1200, 800, DisplayPlacement::Corner),
            (3840, 1180)
        );
    }

    #[test]
    fn placement_wire_roundtrip() {
        assert_eq!(
            DisplayPlacement::from_wire("corner"),
            DisplayPlacement::Corner
        );
        assert_eq!(
            DisplayPlacement::from_wire("RIGHT"),
            DisplayPlacement::Right
        );
        assert_eq!(
            DisplayPlacement::from_wire(" left "),
            DisplayPlacement::Left
        );
        assert_eq!(
            DisplayPlacement::from_wire("unknown"),
            DisplayPlacement::Corner
        );
        assert_eq!(DisplayPlacement::Corner.wire_value(), "corner");
        assert_eq!(DisplayPlacement::Right.wire_value(), "right");
        assert_eq!(DisplayPlacement::Left.wire_value(), "left");
    }

    #[test]
    fn normalizes_even_dimensions_for_portrait_and_landscape() {
        // Odd phone portrait pixels -> clamped even w < h
        let (pw, ph) = normalize_target_dimensions(1261, 2801, Orientation::Portrait);
        assert_eq!((pw, ph), (1260, 2800));
        assert!(pw < ph);
        assert_eq!(pw % 2, 0);
        assert_eq!(ph % 2, 0);

        // Passing portrait numbers with Landscape orientation flips to w > h
        let (lw, lh) = normalize_target_dimensions(1261, 2801, Orientation::Landscape);
        assert_eq!((lw, lh), (2800, 1260));
        assert!(lw > lh);

        // Extreme high resolution clamps safely to 3840x2400
        assert_eq!(
            normalize_target_dimensions(5120, 3200, Orientation::Landscape),
            (3840, 2400)
        );
        // Tiny / zero dimensions clamp safely above minimum
        assert_eq!(
            normalize_target_dimensions(100, 100, Orientation::Portrait),
            (360, 640)
        );
    }

    #[test]
    fn chooses_best_display_mode_for_120hz_and_orientation() {
        let modes = vec![
            DisplayModeCandidate {
                width: 1920,
                height: 1080,
                refresh_hz: 60,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
            DisplayModeCandidate {
                width: 2560,
                height: 1600,
                refresh_hz: 60,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
            DisplayModeCandidate {
                width: 2560,
                height: 1600,
                refresh_hz: 120,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
            DisplayModeCandidate {
                width: 1200,
                height: 2400,
                refresh_hz: 120,
                orientation_raw: DMDO_90_RAW,
            },
        ];

        // Tablet landscape 120Hz selects exact 2560x1600@120Hz
        let best_land = choose_best_display_mode(&modes, 2560, 1600, 120).unwrap();
        assert_eq!(best_land.width, 2560);
        assert_eq!(best_land.height, 1600);
        assert_eq!(best_land.refresh_hz, 120);

        // Phone portrait 120Hz selects native portrait mode over landscape modes
        let best_port = choose_best_display_mode(&modes, 1260, 2520, 120).unwrap();
        assert_eq!(best_port.width, 1200);
        assert_eq!(best_port.height, 2400);
        assert_eq!(best_port.orientation_raw, DMDO_90_RAW);

        // When both native unrotated (orient=0) and rotated (orient=1) portrait modes match,
        // strongly prefer native unrotated DMDO_DEFAULT_RAW to avoid slow DWM rotation passes.
        let portrait_both = vec![
            DisplayModeCandidate {
                width: 1600,
                height: 2560,
                refresh_hz: 120,
                orientation_raw: DMDO_90_RAW,
            },
            DisplayModeCandidate {
                width: 1600,
                height: 2560,
                refresh_hz: 120,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
            DisplayModeCandidate {
                width: 1600,
                height: 2560,
                refresh_hz: 60,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
        ];
        let best_native = choose_best_display_mode(&portrait_both, 1600, 2560, 120).unwrap();
        assert_eq!(best_native.orientation_raw, DMDO_DEFAULT_RAW);
        assert_eq!(best_native.refresh_hz, 120);

        // Even when rotated mode has higher Hz, native unrotated exact geometry wins over rotated.
        let portrait_native_60 = vec![
            DisplayModeCandidate {
                width: 1600,
                height: 2560,
                refresh_hz: 120,
                orientation_raw: DMDO_90_RAW,
            },
            DisplayModeCandidate {
                width: 1600,
                height: 2560,
                refresh_hz: 60,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
        ];
        let best_native_60 =
            choose_best_display_mode(&portrait_native_60, 1600, 2560, 120).unwrap();
        assert_eq!(best_native_60.orientation_raw, DMDO_DEFAULT_RAW);
        assert_eq!(best_native_60.refresh_hz, 60);
    }

    #[test]
    fn computes_windows_ccd_relative_dpi_steps() {
        // Monitor whose recommended DPI is 150% => index 2 => min_scale_rel = -2, max = +4
        assert_eq!(compute_relative_dpi_scale_step(1, -2, 4), -2); // 100%
        assert_eq!(compute_relative_dpi_scale_step(2, -2, 4), 2); // 200% (index 4 - 2)
        assert_eq!(compute_relative_dpi_scale_step(3, -2, 4), 4); // 300% (index 7 - 2 = 5 -> clamped to 4)

        // Monitor whose recommended DPI is 100% => min_scale_rel = 0, max = 4
        assert_eq!(compute_relative_dpi_scale_step(1, 0, 4), 0);
        assert_eq!(compute_relative_dpi_scale_step(2, 0, 4), 4);
    }

    #[test]
    fn protects_physical_monitor_by_default_and_snapshots_virtual_display() {
        let phys = physical_monitor();
        let virt = virtual_monitor();
        let modes = vec![
            DisplayModeCandidate {
                width: 2560,
                height: 1600,
                refresh_hz: 120,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
            DisplayModeCandidate {
                width: 1260,
                height: 2800,
                refresh_hz: 120,
                orientation_raw: DMDO_90_RAW,
            },
        ];

        // 1. Without a virtual monitor and default allow_physical_resize=false -> FallbackPhysical, untouched!
        let mgr_safe = VirtualDisplayManager::new();
        assert!(!mgr_safe.allow_physical_resize());
        let spec = VirtualDisplaySpec {
            width: 1260,
            height: 2800,
            refresh_hz: 120,
            scale: 2,
            orientation: Orientation::Portrait,
            placement: DisplayPlacement::Corner,
        };
        let fallback = mgr_safe.ensure_display_simulated(spec, std::slice::from_ref(&phys), &modes);
        match fallback {
            VirtualDisplayResult::FallbackPhysical {
                driver_detected,
                monitor,
                ..
            } => {
                assert_eq!(driver_detected, VddDriverKind::None);
                assert_eq!(monitor.unwrap().device_name, r"\\.\DISPLAY1");
            }
            other => panic!("expected FallbackPhysical, got {other:?}"),
        }
        assert!(mgr_safe.active_snapshot().is_none());

        // 2. With a virtual monitor -> configures virtual display, snapshots original, and restores cleanly
        let res = mgr_safe.ensure_display_simulated(spec, &[phys.clone(), virt.clone()], &modes);
        match res {
            VirtualDisplayResult::VirtualActive(active) => {
                assert_eq!(active.driver, VddDriverKind::SudoVda);
                assert_eq!(active.monitor.device_name, r"\\.\DISPLAY2");
                assert_eq!(active.monitor.width, 1260);
                assert_eq!(active.monitor.height, 2800);
                assert_eq!(active.monitor.refresh_hz, 120);
                assert_eq!(active.monitor.left, 3840);
                assert_eq!(active.monitor.top, 2160);
                assert_eq!(active.applied_spec.scale, 2);
            }
            other => panic!("expected VirtualActive, got {other:?}"),
        }

        // Snapshot captured original 1920x1080@60Hz at (3840, 0)
        let snap = mgr_safe.active_snapshot().unwrap();
        assert_eq!(snap.device_name, r"\\.\DISPLAY2");
        assert_eq!((snap.width, snap.height, snap.refresh_hz), (1920, 1080, 60));
        assert_eq!((snap.pos_x, snap.pos_y), (3840, 0));

        // Second ensure_display preserves the FIRST original snapshot (does not overwrite it!)
        let land_spec = VirtualDisplaySpec {
            width: 2560,
            height: 1600,
            refresh_hz: 120,
            scale: 2,
            orientation: Orientation::Landscape,
            placement: DisplayPlacement::Right,
        };
        let res2 = mgr_safe.ensure_display_simulated(land_spec, &[phys.clone(), virt], &modes);
        assert!(res2.is_virtual());
        assert_eq!(res2.bounds(), (3840, 0, 2560, 1600));
        let snap_after = mgr_safe.active_snapshot().unwrap();
        assert_eq!((snap_after.width, snap_after.height), (1920, 1080));

        // restore_and_release clears snapshot and is idempotent
        assert!(mgr_safe.restore_and_release());
        assert!(mgr_safe.active_snapshot().is_none());
        assert!(!mgr_safe.restore_and_release());

        // 3. Explicit opt-in allow_physical_resize=true permits physical fallback configuration
        let mgr_opt_in = VirtualDisplayManager::with_allow_physical_resize(true);
        let phys_res = mgr_opt_in.ensure_display_simulated(land_spec, &[phys], &modes);
        assert!(matches!(
            phys_res,
            VirtualDisplayResult::PhysicalConfigured { .. }
        ));
        assert!(mgr_opt_in.active_snapshot().is_some());
    }

    #[test]
    fn desired_orientation_and_driver_metadata_are_consistent() {
        let port_mode = DisplayModeCandidate {
            width: 1200,
            height: 2400,
            refresh_hz: 120,
            orientation_raw: DMDO_270_RAW,
        };
        assert_eq!(
            desired_orientation_raw(Some(port_mode), Orientation::Portrait),
            DMDO_270_RAW
        );
        assert_eq!(
            desired_orientation_raw(Some(port_mode), Orientation::Landscape),
            DMDO_DEFAULT_RAW
        );
        assert_eq!(
            desired_orientation_raw(None, Orientation::Portrait),
            DMDO_90_RAW
        );

        assert!(VddDriverKind::SudoVda.is_available());
        assert!(!VddDriverKind::None.is_available());
        assert_eq!(VddDriverKind::SudoVda.guide_url(), SUDOVDA_RELEASE_URL);
        assert_eq!(VddDriverKind::MttVdd.guide_url(), VDD_GUIDE_URL);
        assert_eq!(VddDriverKind::None.guide_url(), VDD_GUIDE_URL);
    }

    #[test]
    fn drop_invokes_restore_cleanly_without_panicking() {
        let phys = physical_monitor();
        let virt = virtual_monitor();
        let mgr = VirtualDisplayManager::new();
        let spec = VirtualDisplaySpec {
            width: 1920,
            height: 1080,
            refresh_hz: 120,
            scale: 2,
            orientation: Orientation::Landscape,
            placement: DisplayPlacement::Left,
        };
        let res = mgr.ensure_display_simulated(spec, &[phys, virt], &[]);
        assert_eq!(res.device_name(), Some(r"\\.\DISPLAY2"));
        assert_eq!(res.bounds(), (-1920, 0, 1920, 1080));
        assert_eq!(mgr.active_device_name().as_deref(), Some(r"\\.\DISPLAY2"));
        drop(mgr);
    }

    #[test]
    fn persists_and_recovers_display_snapshot_and_decodes_ccd_dpi_percent() {
        assert_eq!(ccd_relative_dpi_to_percent(-2, -2), 100);
        assert_eq!(ccd_relative_dpi_to_percent(-2, 0), 150);
        assert_eq!(ccd_relative_dpi_to_percent(-2, 2), 200);
        assert_eq!(ccd_relative_dpi_to_percent(0, 0), 100);

        let dir = std::env::temp_dir().join(format!("vela-vdd-snap-{}", std::process::id()));
        let path = dir.join("vdd-recovery-snapshot.json");
        let snap = DisplaySnapshot {
            device_name: r"\\.\DISPLAY2".to_string(),
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            pos_x: 3840,
            pos_y: 0,
            orientation_raw: DMDO_DEFAULT_RAW,
            dpi_scale_rel: Some(-2),
            pending_mode_restore: true,
            pending_dpi_restore: true,
        };
        save_recovery_snapshot_to(&path, &snap).unwrap();
        let loaded = load_recovery_snapshot_from(&path).expect("persisted snapshot");
        assert_eq!(loaded, snap);

        // Legacy v0.6.0 snapshots without pending_* fields must deserialize with both pending=true.
        let legacy_json = r#"{
            "device_name": "\\\\.\\DISPLAY2",
            "width": 1920,
            "height": 1080,
            "refresh_hz": 60,
            "pos_x": 3840,
            "pos_y": 0,
            "orientation_raw": 0,
            "dpi_scale_rel": -2
        }"#;
        std::fs::write(&path, legacy_json).unwrap();
        let legacy = load_recovery_snapshot_from(&path).expect("legacy v0.6.0 snapshot");
        assert!(legacy.pending_mode_restore);
        assert!(legacy.pending_dpi_restore);
        assert!(legacy.has_pending_restore());

        clear_recovery_snapshot_at(&path);
        assert!(load_recovery_snapshot_from(&path).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_and_failed_display_restore_retain_pending_snapshot_for_retry_on_exit_and_startup() {
        let dir =
            std::env::temp_dir().join(format!("vela-vdd-partial-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("vdd-recovery-snapshot.json");

        let base_snap = DisplaySnapshot {
            device_name: r"\\.\DISPLAY5".to_string(),
            width: 1920,
            height: 1080,
            refresh_hz: 120,
            pos_x: 3840,
            pos_y: 0,
            orientation_raw: DMDO_DEFAULT_RAW,
            dpi_scale_rel: Some(-2),
            pending_mode_restore: true,
            pending_dpi_restore: true,
        };

        // 1. Startup recovery: display temporarily detached -> both mode & DPI fail -> Failed,
        //    snapshot MUST remain on disk verbatim for retry.
        save_recovery_snapshot_to(&path, &base_snap).unwrap();
        let r1 = recover_orphaned_snapshot_at_with_ops(&path, |_| Err(-1), |_, _| false);
        assert_eq!(r1, Some(SnapshotRestoreStatus::Failed));
        let after_fail = load_recovery_snapshot_from(&path).expect("snapshot retained on failure");
        assert!(after_fail.pending_mode_restore);
        assert!(after_fail.pending_dpi_restore);

        // 2. Display reattached: mode restores cleanly, DPI fails -> Partial,
        //    snapshot MUST remain on disk with pending_mode_restore=false, pending_dpi_restore=true.
        let r2 = recover_orphaned_snapshot_at_with_ops(&path, |_| Ok(()), |_, _| false);
        assert_eq!(
            r2,
            Some(SnapshotRestoreStatus::Partial {
                mode_restored: true,
                dpi_restored: false,
            })
        );
        let after_partial =
            load_recovery_snapshot_from(&path).expect("snapshot retained on partial restore");
        assert!(!after_partial.pending_mode_restore);
        assert!(after_partial.pending_dpi_restore);

        // 3. Subsequent retry: mode MUST NOT be re-invoked (already restored!), only DPI retries ->
        //    Complete, and snapshot is finally cleared from disk.
        let mut mode_called = false;
        let mut dpi_arg = None;
        let r3 = recover_orphaned_snapshot_at_with_ops(
            &path,
            |_| {
                mode_called = true;
                Ok(())
            },
            |_, rel| {
                dpi_arg = Some(rel);
                true
            },
        );
        assert_eq!(r3, Some(SnapshotRestoreStatus::Complete));
        assert!(
            !mode_called,
            "already-restored mode should not be re-applied"
        );
        assert_eq!(dpi_arg, Some(-2));
        assert!(
            load_recovery_snapshot_from(&path).is_none(),
            "snapshot must be removed once complete"
        );

        // 4. Exit restore path (`VirtualDisplayManager::restore_and_release_with_ops`):
        //    DPI succeeds while mode fails -> Partial, retains in-memory & disk snapshot for retry.
        let mgr = VirtualDisplayManager::new();
        {
            let mut g = mgr.state.lock().unwrap();
            g.original_snapshot = Some(base_snap.clone());
            g.simulated_only = false;
        }
        save_recovery_snapshot_to(&path, &base_snap).unwrap();
        let e1 = mgr.restore_and_release_with_ops(&path, |_| Err(-2), |_, _| true);
        assert_eq!(
            e1,
            Some(SnapshotRestoreStatus::Partial {
                mode_restored: false,
                dpi_restored: true,
            })
        );
        let in_mem = mgr
            .active_snapshot()
            .expect("un-restored mode must remain in manager for retry");
        assert!(in_mem.pending_mode_restore);
        assert!(!in_mem.pending_dpi_restore);
        let on_disk = load_recovery_snapshot_from(&path).expect("partial snapshot on disk");
        assert_eq!(on_disk, in_mem);

        // Retry exit restore once monitor is available again -> only mode runs -> Complete & cleared!
        let mut dpi_called = false;
        let e2 = mgr.restore_and_release_with_ops(
            &path,
            |_| Ok(()),
            |_, _| {
                dpi_called = true;
                true
            },
        );
        assert_eq!(e2, Some(SnapshotRestoreStatus::Complete));
        assert!(!dpi_called, "already-restored DPI should not be re-applied");
        assert!(mgr.active_snapshot().is_none());
        assert!(load_recovery_snapshot_from(&path).is_none());

        // Subsequent call is a safe idempotent no-op.
        assert_eq!(
            mgr.restore_and_release_with_ops(&path, |_| Ok(()), |_, _| true),
            None
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "Live Windows 11 VDD exit, unavailable-display retention, reattach & startup recovery verification"]
    fn live_windows_vdd_exit_detached_reattach_and_startup_recovery() {
        let dir =
            std::env::temp_dir().join(format!("vela-vdd-live-recovery-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let snap_path = dir.join("vdd-recovery-snapshot.json");

        let monitors = crate::display::enumerate_monitors();
        let primary = crate::display::find_primary_monitor(&monitors).expect("primary monitor");
        let vdd_mon = monitors
            .iter()
            .find(|m| m.is_virtual)
            .cloned()
            .expect("active Windows VDD monitor (e.g. MttVdd) required for live test");
        println!(
            "[vdd-live] primary={} ({}x{}@{}Hz) virtual={} ({}x{}@{}Hz)",
            primary.device_name,
            primary.width,
            primary.height,
            primary.refresh_hz,
            vdd_mon.device_name,
            vdd_mon.width,
            vdd_mon.height,
            vdd_mon.refresh_hz
        );

        // 1. Physical primary monitor default protection check
        let mgr_default = VirtualDisplayManager::new();
        assert!(!mgr_default.allow_physical_resize());

        // 2. Unavailable/detached display -> recovery MUST return Failed and retain snapshot on disk.
        let detached_snap = DisplaySnapshot {
            device_name: r"\\.\DISPLAY99".to_string(),
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            pos_x: 3840,
            pos_y: 0,
            orientation_raw: DMDO_DEFAULT_RAW,
            dpi_scale_rel: Some(0),
            pending_mode_restore: true,
            pending_dpi_restore: true,
        };
        save_recovery_snapshot_to(&snap_path, &detached_snap).unwrap();
        let detached_res = recover_orphaned_snapshot_at_with_ops(
            &snap_path,
            |s| {
                windows_impl::apply_devmode_win32(
                    &s.device_name,
                    s.width as u16,
                    s.height as u16,
                    s.refresh_hz as u16,
                    s.pos_x,
                    s.pos_y,
                    s.orientation_raw,
                )
            },
            |s, rel| windows_impl::set_dpi_scale_rel_win32(&s.device_name, rel),
        );
        assert_eq!(detached_res, Some(SnapshotRestoreStatus::Failed));
        assert!(
            load_recovery_snapshot_from(&snap_path).is_some(),
            "Detached display snapshot MUST be preserved on disk for retry"
        );
        println!("[vdd-live] detached display check PASS: Failed + snapshot preserved");

        // 3. Reattach / startup crash-recovery simulation on real VDD monitor:
        //    Snapshot real VDD, mutate its mode, then recover via startup recovery -> Complete & cleared!
        let (_orig_dm, mut orig_snap) =
            windows_impl::snapshot_devmode_win32(&vdd_mon.device_name).expect("snapshot live VDD");
        orig_snap.dpi_scale_rel =
            windows_impl::get_dpi_scale_info_win32(&vdd_mon.device_name).map(|(_, cur, _)| cur);
        orig_snap.pending_mode_restore = true;
        orig_snap.pending_dpi_restore = orig_snap.dpi_scale_rel.is_some();
        save_recovery_snapshot_to(&snap_path, &orig_snap).unwrap();

        // Simulate partial restore: mode succeeds, DPI temporarily fails -> snapshot stays with only DPI pending!
        let partial_res = recover_orphaned_snapshot_at_with_ops(
            &snap_path,
            |s| {
                windows_impl::apply_devmode_win32(
                    &s.device_name,
                    s.width as u16,
                    s.height as u16,
                    s.refresh_hz as u16,
                    s.pos_x,
                    s.pos_y,
                    s.orientation_raw,
                )
            },
            |_, _| false,
        );
        if orig_snap.dpi_scale_rel.is_some() {
            assert_eq!(
                partial_res,
                Some(SnapshotRestoreStatus::Partial {
                    mode_restored: true,
                    dpi_restored: false,
                })
            );
            let partial_disk =
                load_recovery_snapshot_from(&snap_path).expect("partial snapshot preserved");
            assert!(!partial_disk.pending_mode_restore);
            assert!(partial_disk.pending_dpi_restore);
            println!("[vdd-live] partial DPI failure check PASS: mode restored, DPI retained");
        }

        // Now complete recovery with live Win32 DPI API -> Complete & file removed!
        let complete_res = recover_orphaned_snapshot_at_with_ops(
            &snap_path,
            |s| {
                windows_impl::apply_devmode_win32(
                    &s.device_name,
                    s.width as u16,
                    s.height as u16,
                    s.refresh_hz as u16,
                    s.pos_x,
                    s.pos_y,
                    s.orientation_raw,
                )
            },
            |s, rel| windows_impl::set_dpi_scale_rel_win32(&s.device_name, rel),
        );
        assert_eq!(complete_res, Some(SnapshotRestoreStatus::Complete));
        assert!(
            load_recovery_snapshot_from(&snap_path).is_none(),
            "Snapshot must be cleared once completely restored"
        );
        println!("[vdd-live] startup complete recovery PASS: restored & snapshot cleared");

        // 4. Normal session ensure_display -> restore_and_release exit flow on real VDD!
        let spec = VirtualDisplaySpec {
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            scale: 1,
            orientation: Orientation::Landscape,
            placement: DisplayPlacement::Right,
        };
        let res = mgr_default.ensure_display(spec);
        assert!(res.is_virtual(), "Expected active virtual display: {res:?}");
        let real_snap_path =
            config::vdd_recovery_snapshot_path(crate::service::is_running_as_system());
        assert!(
            load_recovery_snapshot_from(&real_snap_path).is_some(),
            "Active session must persist pre-session snapshot"
        );
        let exit_status = mgr_default.restore_and_release_detailed_at(&real_snap_path);
        assert_eq!(exit_status, Some(SnapshotRestoreStatus::Complete));
        assert!(
            load_recovery_snapshot_from(&real_snap_path).is_none(),
            "Normal exit restore must clear recovery snapshot once complete"
        );

        // Verify physical primary monitor stayed completely untouched
        let monitors_after = crate::display::enumerate_monitors();
        let primary_after =
            crate::display::find_primary_monitor(&monitors_after).expect("primary after");
        assert_eq!(
            (
                primary_after.width,
                primary_after.height,
                primary_after.left,
                primary_after.top
            ),
            (primary.width, primary.height, primary.left, primary.top),
            "Physical primary display must never be altered by default"
        );
        println!("[vdd-live] normal exit restore + primary protection PASS!");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_ensure_display_and_restore_are_strictly_serialized_with_intact_snapshots() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!(
            "vela-vdd-concurrent-serialize-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let snap_path = dir.join("vdd-recovery-snapshot.json");

        let mgr = Arc::new(VirtualDisplayManager::new());
        let monitors = Arc::new(vec![
            MonitorDescriptor {
                device_name: r"\\.\DISPLAY1".into(),
                adapter_string: "Primary GPU".into(),
                is_primary: true,
                is_virtual: false,
                left: 0,
                top: 0,
                width: 2560,
                height: 1440,
                scale: 1,
                refresh_hz: 60,
            },
            MonitorDescriptor {
                device_name: r"\\.\DISPLAY2".into(),
                adapter_string: "SudoVDA Virtual Display".into(),
                is_primary: false,
                is_virtual: true,
                left: 2560,
                top: 0,
                width: 1920,
                height: 1080,
                scale: 1,
                refresh_hz: 60,
            },
        ]);
        let modes = Arc::new(vec![DisplayModeCandidate {
            width: 2560,
            height: 1600,
            refresh_hz: 120,
            orientation_raw: DMDO_DEFAULT_RAW,
        }]);

        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_overlap = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();

        for i in 0..8usize {
            let mgr_t = Arc::clone(&mgr);
            let mons_t = Arc::clone(&monitors);
            let modes_t = Arc::clone(&modes);
            let snap_t = snap_path.clone();
            let in_f = Arc::clone(&in_flight);
            let max_o = Arc::clone(&max_overlap);
            handles.push(std::thread::spawn(move || {
                for iter in 0..6usize {
                    if (i + iter).is_multiple_of(2) {
                        let res = mgr_t.ensure_display_simulated_with_hook(
                            VirtualDisplaySpec {
                                width: 2560,
                                height: 1600,
                                refresh_hz: 120,
                                scale: 2,
                                orientation: Orientation::Landscape,
                                placement: DisplayPlacement::Corner,
                            },
                            &mons_t,
                            &modes_t,
                            || {
                                let cur = in_f.fetch_add(1, Ordering::SeqCst) + 1;
                                max_o.fetch_max(cur, Ordering::SeqCst);
                                std::thread::sleep(Duration::from_millis(4));
                                in_f.fetch_sub(1, Ordering::SeqCst);
                            },
                        );
                        assert!(res.is_virtual());
                    } else {
                        let _ = mgr_t.restore_and_release_with_ops(
                            &snap_t,
                            |snap| {
                                let cur = in_f.fetch_add(1, Ordering::SeqCst) + 1;
                                max_o.fetch_max(cur, Ordering::SeqCst);
                                assert_eq!(snap.device_name, r"\\.\DISPLAY2");
                                assert_eq!((snap.width, snap.height), (1920, 1080));
                                std::thread::sleep(Duration::from_millis(4));
                                in_f.fetch_sub(1, Ordering::SeqCst);
                                Ok(())
                            },
                            |_, _| true,
                        );
                    }
                }
            }));
        }

        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(
            max_overlap.load(Ordering::SeqCst),
            1,
            "op_lock must strictly serialize all ensure_display and restore_and_release Win32 operations"
        );

        // Final restore leaves clean state and never strands a snapshot.
        let _ = mgr.restore_and_release_detailed_at(&snap_path);
        assert!(mgr.active_snapshot().is_none());
        assert!(mgr.active_device_name().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clamped_ccd_dpi_scale_step_reports_real_final_monitor_scale_not_requested_scale() {
        // Simulate a 1080p virtual display whose CCD recommended DPI is 100% (min_rel=0) and max
        // supported DPI step is 125% (max_rel=1). Requesting scale=2 (200%) clamps to step +1
        // (125% -> protocol scale 1), so even when CCD returns success (`dpi_applied == true`),
        // `build_applied_display_spec` MUST report `final_monitor.scale` (1), NEVER requested 2!
        let requested = VirtualDisplaySpec {
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            scale: 2,
            orientation: Orientation::Landscape,
            placement: DisplayPlacement::Corner,
        };
        let clamped_rel = compute_relative_dpi_scale_step(requested.scale, 0, 1);
        assert_eq!(clamped_rel, 1);
        let actual_pct = ccd_relative_dpi_to_percent(0, clamped_rel);
        assert_eq!(actual_pct, 125);
        let actual_scale = crate::display::dpi_percent_to_scale(actual_pct);
        assert_eq!(actual_scale, 1);

        let final_monitor = MonitorDescriptor {
            device_name: r"\\.\DISPLAY2".into(),
            adapter_string: "SudoMaker Virtual Display Adapter".into(),
            is_primary: false,
            is_virtual: true,
            left: 3840,
            top: 0,
            width: 1920,
            height: 1080,
            scale: actual_scale,
            refresh_hz: 60,
        };
        let applied = build_applied_display_spec(&final_monitor, requested.placement);
        assert_eq!(
            applied.scale, 1,
            "applied_spec.scale must report real OS final_monitor.scale (1), not requested norm.scale (2)"
        );
        assert_eq!((applied.width, applied.height), (1920, 1080));
        assert_eq!(applied.orientation, Orientation::Landscape);
    }
}
