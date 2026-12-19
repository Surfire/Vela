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
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use tracing::{info, warn};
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

/// Schema version for the multi-device keyed `vdd-recovery-snapshot.json` file.
const RECOVERY_SNAPSHOT_STORE_VERSION: u32 = 2;

/// Normalizes a Win32 GDI device name (e.g. `\\.\DISPLAY2`) to a canonical case-insensitive key.
fn normalize_device_key(device_name: &str) -> String {
    device_name.trim().to_ascii_uppercase()
}

/// Versioned per-device crash-recovery snapshot store persisted in `vdd-recovery-snapshot.json`.
///
/// Keyed by normalized uppercase device name so mutating display B never overwrites an
/// un-restored pending baseline for display A.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverySnapshotStore {
    pub version: u32,
    pub devices: BTreeMap<String, DisplaySnapshot>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PersistedRecoveryFile {
    Store(RecoverySnapshotStore),
    LegacySingle(DisplaySnapshot),
}

struct EntryRestoreOutcome {
    status: SnapshotRestoreStatus,
    remaining: Option<DisplaySnapshot>,
    mode_restored: bool,
    dpi_restored: bool,
}

fn restore_snapshot_entry<FMode, FDpi>(
    snap: &DisplaySnapshot,
    restore_mode: &mut FMode,
    restore_dpi: &mut FDpi,
) -> EntryRestoreOutcome
where
    FMode: FnMut(&DisplaySnapshot) -> Result<(), i32>,
    FDpi: FnMut(&DisplaySnapshot, i32) -> bool,
{
    let mut next = snap.clone();
    if next.dpi_scale_rel.is_none() {
        next.pending_dpi_restore = false;
    }

    let need_mode = next.needs_mode_restore();
    let need_dpi = next.needs_dpi_restore();

    if !need_mode && !need_dpi {
        return EntryRestoreOutcome {
            status: SnapshotRestoreStatus::Complete,
            remaining: None,
            mode_restored: false,
            dpi_restored: false,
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
        return EntryRestoreOutcome {
            status: SnapshotRestoreStatus::Complete,
            remaining: None,
            mode_restored,
            dpi_restored,
        };
    }

    let status = if mode_restored || dpi_restored {
        SnapshotRestoreStatus::Partial {
            mode_restored,
            dpi_restored,
        }
    } else {
        SnapshotRestoreStatus::Failed
    };

    EntryRestoreOutcome {
        status,
        remaining: Some(next),
        mode_restored,
        dpi_restored,
    }
}

/// Reads all persisted per-device crash-recovery snapshots from `path`.
///
/// Transparently migrates legacy single-`DisplaySnapshot` JSON files into a single-entry map.
pub fn load_recovery_snapshots_from(path: &Path) -> BTreeMap<String, DisplaySnapshot> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    match serde_json::from_str::<PersistedRecoveryFile>(&raw) {
        Ok(PersistedRecoveryFile::Store(store)) => {
            let mut normalized = BTreeMap::new();
            for (k, snap) in store.devices {
                let key = if !snap.device_name.trim().is_empty() {
                    normalize_device_key(&snap.device_name)
                } else {
                    normalize_device_key(&k)
                };
                if !key.is_empty() {
                    normalized.insert(key, snap);
                }
            }
            normalized
        }
        Ok(PersistedRecoveryFile::LegacySingle(snap)) => {
            let mut map = BTreeMap::new();
            let key = normalize_device_key(&snap.device_name);
            if !key.is_empty() {
                map.insert(key, snap);
            }
            map
        }
        Err(_) => BTreeMap::new(),
    }
}

/// Persists the entire per-device recovery snapshot map atomically to `path`, removing the file
/// when `snapshots` is empty.
pub fn save_recovery_snapshots_to(
    path: &Path,
    snapshots: &BTreeMap<String, DisplaySnapshot>,
) -> anyhow::Result<()> {
    if snapshots.is_empty() {
        clear_recovery_snapshot_at(path);
        return Ok(());
    }
    let store = RecoverySnapshotStore {
        version: RECOVERY_SNAPSHOT_STORE_VERSION,
        devices: snapshots.clone(),
    };
    let json = serde_json::to_string_pretty(&store)?;
    config::write_file_atomic_hardened(path, format!("{json}\n").as_bytes())
}

/// Atomically upserts a single device's pre-session [`DisplaySnapshot`] into `path` without
/// overwriting pending snapshots for other display devices.
///
/// If `path` currently holds a legacy single-snapshot JSON file, its entry is transparently
/// migrated and preserved alongside `snapshot`.
pub fn save_recovery_snapshot_to(path: &Path, snapshot: &DisplaySnapshot) -> anyhow::Result<()> {
    let mut snapshots = load_recovery_snapshots_from(path);
    let key = normalize_device_key(&snapshot.device_name);
    if !key.is_empty() {
        snapshots.insert(key, snapshot.clone());
    }
    save_recovery_snapshots_to(path, &snapshots)
}

/// Reads the first persisted crash-recovery [`DisplaySnapshot`] from `path`, if present and valid.
pub fn load_recovery_snapshot_from(path: &Path) -> Option<DisplaySnapshot> {
    load_recovery_snapshots_from(path).into_values().next()
}

/// Removes a single device's recovery snapshot from `path`, preserving any other pending devices
/// and deleting the file once no devices remain.
pub fn remove_recovery_snapshot_device_at(path: &Path, device_name: &str) {
    let mut snapshots = load_recovery_snapshots_from(path);
    let key = normalize_device_key(device_name);
    if snapshots.remove(&key).is_none() {
        if snapshots.is_empty() {
            clear_recovery_snapshot_at(path);
        }
        return;
    }
    if let Err(err) = save_recovery_snapshots_to(path, &snapshots) {
        warn!(
            "Failed to update VDD recovery snapshot store at {}: {err:#}",
            path.display()
        );
    }
}

/// Removes the persisted crash-recovery snapshot file at `path` (best-effort).
pub fn clear_recovery_snapshot_at(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// Fast check for whether `path` currently has at least one pending display recovery snapshot.
pub fn has_pending_recovery_snapshots_at(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    load_recovery_snapshots_from(path)
        .values()
        .any(DisplaySnapshot::has_pending_restore)
}

/// Fast check for whether the active process recovery file has any pending display snapshots.
pub fn has_pending_recovery_snapshots() -> bool {
    let path = config::vdd_recovery_snapshot_path(crate::service::is_running_as_system());
    has_pending_recovery_snapshots_at(&path)
}

/// Shared recovery state machine used by exit restore (`restore_and_release`).
/// Distinguishes complete, partial, and failed recovery for a single device, removing ONLY that
/// device's entry from `path` on complete success while preserving other devices' pending entries.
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
    let mut mode_once = Some(restore_mode);
    let mut dpi_once = Some(restore_dpi);
    let outcome = restore_snapshot_entry(
        snap,
        &mut |s| match mode_once.take() {
            Some(f) => f(s),
            None => Ok(()),
        },
        &mut |s, rel| match dpi_once.take() {
            Some(f) => f(s, rel),
            None => true,
        },
    );

    match outcome.remaining {
        None => {
            remove_recovery_snapshot_device_at(path, &snap.device_name);
            SnapshotRestoreAttempt {
                status: SnapshotRestoreStatus::Complete,
                remaining: None,
            }
        }
        Some(next) => {
            if let Err(err) = save_recovery_snapshot_to(path, &next) {
                warn!(
                    "Failed to persist remaining VDD recovery snapshot to {}: {err:#}",
                    path.display()
                );
            }
            SnapshotRestoreAttempt {
                status: outcome.status,
                remaining: Some(next),
            }
        }
    }
}

/// Checks for orphaned pre-session `DisplaySnapshot` entries at `path` and executes recovery
/// across all non-excluded devices using the provided restore callbacks.
///
/// Devices matching `exclude_device` (e.g. a display actively owned by a live session during
/// `WM_DISPLAYCHANGE`) are left untouched in `path`. Returns `None` when no non-excluded
/// snapshots exist.
pub fn recover_orphaned_snapshots_at_with_ops_excluding<FMode, FDpi>(
    path: &Path,
    exclude_device: Option<&str>,
    mut restore_mode: FMode,
    mut restore_dpi: FDpi,
) -> Option<SnapshotRestoreStatus>
where
    FMode: FnMut(&DisplaySnapshot) -> Result<(), i32>,
    FDpi: FnMut(&DisplaySnapshot, i32) -> bool,
{
    let snapshots = load_recovery_snapshots_from(path);
    if snapshots.is_empty() {
        return None;
    }
    let excluded_key = exclude_device.map(normalize_device_key);

    let mut remaining_map = BTreeMap::new();
    let mut attempted = 0usize;
    let mut any_pending_after = false;
    let mut any_mode_restored = false;
    let mut any_dpi_restored = false;
    let mut any_completed = false;

    for (key, snap) in snapshots {
        if excluded_key.as_deref() == Some(key.as_str()) {
            remaining_map.insert(key, snap);
            continue;
        }
        attempted += 1;
        let outcome = restore_snapshot_entry(&snap, &mut restore_mode, &mut restore_dpi);
        any_mode_restored |= outcome.mode_restored;
        any_dpi_restored |= outcome.dpi_restored;
        if let Some(rem) = outcome.remaining {
            any_pending_after = true;
            remaining_map.insert(key, rem);
        } else {
            any_completed = true;
        }
    }

    if attempted == 0 {
        return None;
    }

    if let Err(err) = save_recovery_snapshots_to(path, &remaining_map) {
        warn!(
            "Failed to persist updated VDD recovery snapshot store to {}: {err:#}",
            path.display()
        );
    }

    let status = if !any_pending_after {
        SnapshotRestoreStatus::Complete
    } else if any_mode_restored || any_dpi_restored || any_completed {
        SnapshotRestoreStatus::Partial {
            mode_restored: any_mode_restored,
            dpi_restored: any_dpi_restored,
        }
    } else {
        SnapshotRestoreStatus::Failed
    };
    Some(status)
}

/// Prunes recovery snapshot entries at `path` whose display adapter device name no longer exists
/// in Windows display adapter enumeration (e.g. vanished ghost `\\.\DISPLAY15` entries left behind
/// after an IddCx/MTT VDD device restart), while strictly preserving `exclude_device` and every
/// device whose adapter still exists (including detached physical or virtual monitors).
///
/// Returns the list of pruned device names.
pub fn prune_missing_device_snapshots_at<FExists>(
    path: &Path,
    exclude_device: Option<&str>,
    mut device_exists: FExists,
) -> Vec<String>
where
    FExists: FnMut(&str) -> bool,
{
    let snapshots = load_recovery_snapshots_from(path);
    if snapshots.is_empty() {
        return Vec::new();
    }
    let excluded_key = exclude_device.map(normalize_device_key);
    let mut kept = BTreeMap::new();
    let mut pruned = Vec::new();

    for (key, snap) in snapshots {
        if excluded_key.as_deref() == Some(key.as_str()) || device_exists(&snap.device_name) {
            kept.insert(key, snap);
        } else {
            info!(
                "Pruning vanished ghost display recovery snapshot for '{}' (device no longer present in display adapter enumeration)",
                snap.device_name
            );
            pruned.push(snap.device_name);
        }
    }

    if !pruned.is_empty()
        && let Err(err) = save_recovery_snapshots_to(path, &kept)
    {
        warn!(
            "Failed to persist pruned VDD recovery snapshot store to {}: {err:#}",
            path.display()
        );
    }

    pruned
}

/// Runs orphaned recovery across all non-excluded devices in `path` and, if any entry failed or
/// only partially restored, prunes entries whose display adapter no longer exists at all in
/// Windows adapter enumeration (`!device_exists(name)`).
///
/// Existing-but-detached adapters (`device_exists == true`) and `exclude_device` are NEVER pruned.
pub fn recover_orphaned_snapshots_at_with_ops_and_prune_excluding<FMode, FDpi, FExists>(
    path: &Path,
    exclude_device: Option<&str>,
    restore_mode: FMode,
    restore_dpi: FDpi,
    device_exists: FExists,
) -> Option<SnapshotRestoreStatus>
where
    FMode: FnMut(&DisplaySnapshot) -> Result<(), i32>,
    FDpi: FnMut(&DisplaySnapshot, i32) -> bool,
    FExists: FnMut(&str) -> bool,
{
    let status = recover_orphaned_snapshots_at_with_ops_excluding(
        path,
        exclude_device,
        restore_mode,
        restore_dpi,
    )?;
    if matches!(
        status,
        SnapshotRestoreStatus::Failed | SnapshotRestoreStatus::Partial { .. }
    ) {
        let pruned = prune_missing_device_snapshots_at(path, exclude_device, device_exists);
        if !pruned.is_empty() {
            let excluded_key = exclude_device.map(normalize_device_key);
            let has_other_pending = load_recovery_snapshots_from(path).iter().any(|(k, snap)| {
                excluded_key.as_deref() != Some(k.as_str()) && snap.has_pending_restore()
            });
            if !has_other_pending {
                return Some(SnapshotRestoreStatus::Complete);
            }
        }
    }
    Some(status)
}

/// Checks for orphaned pre-session `DisplaySnapshot` entries at `path` and executes recovery using
/// the provided restore callbacks, returning `None` if no snapshots exist.
pub fn recover_orphaned_snapshot_at_with_ops<FMode, FDpi>(
    path: &Path,
    restore_mode: FMode,
    restore_dpi: FDpi,
) -> Option<SnapshotRestoreStatus>
where
    FMode: FnMut(&DisplaySnapshot) -> Result<(), i32>,
    FDpi: FnMut(&DisplaySnapshot, i32) -> bool,
{
    recover_orphaned_snapshots_at_with_ops_excluding(path, None, restore_mode, restore_dpi)
}

fn device_exists_in_display_adapters(device_name: &str) -> bool {
    #[cfg(windows)]
    {
        windows_impl::device_exists_in_display_adapters_win32(device_name)
    }
    #[cfg(not(windows))]
    {
        let _ = device_name;
        true
    }
}

/// Checks for orphaned pre-session `DisplaySnapshot` entries persisted before an unclean exit /
/// crash or a previous partial/failed restore, skipping `exclude_device` if provided, and removes
/// each recovered device entry ONLY upon complete success (or prunes permanently vanished ghost
/// adapters that no longer exist at all in Windows adapter enumeration).
pub fn recover_orphaned_snapshot_detailed_excluding(
    exclude_device: Option<&str>,
) -> Option<SnapshotRestoreStatus> {
    let path = config::vdd_recovery_snapshot_path(crate::service::is_running_as_system());
    recover_orphaned_snapshots_at_with_ops_and_prune_excluding(
        &path,
        exclude_device,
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
        device_exists_in_display_adapters,
    )
}

/// Checks for orphaned pre-session `DisplaySnapshot` entries persisted before an unclean exit /
/// crash or a previous partial/failed restore, attempts to restore only remaining pending
/// components, and removes each device entry ONLY upon complete success.
pub fn recover_orphaned_snapshot_detailed() -> Option<SnapshotRestoreStatus> {
    recover_orphaned_snapshot_detailed_excluding(None)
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
        || combined.contains("orayidd")
        || combined.contains("oray virtual")
        || combined.contains("sunlogin")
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

/// Computes the union desktop bounding rectangle `(left, top, width, height)` over all active
/// non-virtual (physical) monitors in `monitors`.
///
/// Multi-physical-monitor hosts (e.g. `DISPLAY1 (0, 0, 2560x1440)` + `DISPLAY2 (2560, 0, 2560x1440)`)
/// must anchor virtual display placement against this union bounding box rather than only the
/// primary monitor; otherwise `DisplayPlacement::Right` computes `(2560, 0)` and overlaps
/// `DISPLAY2`, failing GDI re-attach with `DISP_CHANGE_BADMODE (-2)` or teleporting the VDD on
/// top of a physical monitor during rotation.
///
/// Falls back to the primary monitor's bounds if all enumerated monitors are virtual, or `None`
/// if `monitors` is empty.
pub fn compute_physical_desktop_bounds(
    monitors: &[MonitorDescriptor],
) -> Option<(i32, i32, i32, i32)> {
    let mut physical = monitors.iter().filter(|m| !m.is_virtual).peekable();
    if physical.peek().is_some() {
        let mut min_left = i32::MAX;
        let mut min_top = i32::MAX;
        let mut max_right = i32::MIN;
        let mut max_bottom = i32::MIN;
        for m in physical {
            let right = m.left.saturating_add(i32::from(m.width).max(1));
            let bottom = m.top.saturating_add(i32::from(m.height).max(1));
            min_left = min_left.min(m.left);
            min_top = min_top.min(m.top);
            max_right = max_right.max(right);
            max_bottom = max_bottom.max(bottom);
        }
        let width = max_right.saturating_sub(min_left).max(1);
        let height = max_bottom.saturating_sub(min_top).max(1);
        return Some((min_left, min_top, width, height));
    }
    find_primary_monitor(monitors).map(|p| {
        (
            p.left,
            p.top,
            i32::from(p.width).max(1),
            i32::from(p.height).max(1),
        )
    })
}

/// Computes the virtual monitor's top-left desktop origin `(x, y)` relative to the desktop bounds.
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

/// Human-readable Win32 `DISP_CHANGE_*` return code label for diagnostic logs.
pub fn disp_change_code_name(code: i32) -> &'static str {
    match code {
        0 => "DISP_CHANGE_SUCCESSFUL",
        1 => "DISP_CHANGE_RESTART",
        -1 => "DISP_CHANGE_FAILED",
        -2 => "DISP_CHANGE_BADMODE",
        -3 => "DISP_CHANGE_NOTUPDATED",
        -4 => "DISP_CHANGE_BADFLAGS",
        -5 => "DISP_CHANGE_BADPARAM",
        -6 => "DISP_CHANGE_BADDUALVIEW",
        _ => "DISP_CHANGE_UNKNOWN",
    }
}

/// Returns `true` ONLY when detaching `target_device` from the Windows desktop topology is
/// provably safe under all three strict invariants:
/// 1. At least 2 active monitors are currently attached (`monitors.len() >= 2`).
/// 2. `target_device` matches an active virtual display (`is_virtual == true`).
/// 3. That target display is NOT the primary display (`is_primary == false`).
pub fn can_safely_detach_virtual_display(
    target_device: &str,
    monitors: &[MonitorDescriptor],
) -> bool {
    let needle = target_device.trim();
    if needle.is_empty() || monitors.len() < 2 {
        return false;
    }
    let Some(target) = monitors
        .iter()
        .find(|m| m.device_name.eq_ignore_ascii_case(needle))
    else {
        return false;
    };
    target.is_virtual && !target.is_primary
}

/// Selects a guaranteed-safe native unrotated landscape `(width, height, refresh_hz)` for
/// re-attaching a previously detached virtual display before applying the client's target
/// portrait/high-DPI/custom mode. Avoids `DISP_CHANGE_BADMODE` when re-attaching directly into
/// rotated portrait tablet resolutions like `1848x2960`.
pub fn choose_safe_reattach_dimensions(modes: &[DisplayModeCandidate]) -> (u16, u16, u16) {
    let best = modes
        .iter()
        .copied()
        .filter(|m| {
            m.orientation_raw == DMDO_DEFAULT_RAW
                && m.width >= m.height
                && m.width >= 640
                && m.height >= 480
        })
        .min_by_key(|m| {
            let exact_1080p: u64 = if m.width == 1920 && m.height == 1080 {
                0
            } else {
                1
            };
            let dist = u64::from(m.width.abs_diff(1920)) + u64::from(m.height.abs_diff(1080));
            let hz_diff = u64::from(m.refresh_hz.abs_diff(60));
            (exact_1080p, dist, hz_diff)
        });
    match best {
        Some(m) => (m.width, m.height, normalize_refresh_hz(m.refresh_hz)),
        None => (1920, 1080, 60),
    }
}

/// Minimum settle cooldown after detaching a virtual display before attempting re-attach so
/// Windows PnP / CCD / IddCx teardown finishes cleanly instead of colliding with reconnect.
pub const POST_DETACH_SETTLE_COOLDOWN: std::time::Duration = std::time::Duration::from_millis(350);

/// Maximum bounded wait confirming a detached virtual display actually left live enumeration.
pub const DETACH_SETTLE_MAX_WAIT: std::time::Duration = std::time::Duration::from_millis(600);

/// Maximum bounded reconcile attempts when bringing a detached virtual display back online.
pub const REATTACH_MAX_ATTEMPTS: usize = 3;

/// One concrete display-mode application candidate in a prioritized fallback plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeApplyStep {
    pub width: u16,
    pub height: u16,
    pub refresh_hz: u16,
    pub pos_x: i32,
    pub pos_y: i32,
    pub orientation_raw: u32,
}

/// Pure-Rust representation of one inactive Windows CCD virtual display path candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CcdVirtualPathCandidate {
    pub path_index: usize,
    pub score: u8,
    pub adapter_key: (i32, u32),
    pub target_id: u32,
}

/// Ranks inactive CCD virtual display paths deterministically (highest score first, then lowest
/// path index) and deduplicates multiple candidate paths targeting the same `(adapter, target_id)`.
pub fn rank_ccd_virtual_path_candidates(
    candidates: Vec<CcdVirtualPathCandidate>,
) -> Vec<CcdVirtualPathCandidate> {
    let mut ranked: Vec<CcdVirtualPathCandidate> =
        candidates.into_iter().filter(|c| c.score > 0).collect();
    ranked.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.path_index.cmp(&b.path_index))
    });
    let mut seen_targets = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(ranked.len());
    for cand in ranked {
        if seen_targets.insert((cand.adapter_key, cand.target_id)) {
            out.push(cand);
        }
    }
    out
}

/// Returns `true` when the live display mode already matches the requested geometry, refresh rate,
/// desktop origin, and orientation so redundant `ChangeDisplaySettingsExW` DWM resets can be skipped.
#[allow(clippy::too_many_arguments)]
pub const fn devmode_already_matches(
    cur_w: u32,
    cur_h: u32,
    cur_hz: u32,
    cur_x: i32,
    cur_y: i32,
    cur_orient: u32,
    target_w: u16,
    target_h: u16,
    target_hz: u16,
    target_x: i32,
    target_y: i32,
    target_orient: u32,
) -> bool {
    cur_w == target_w as u32
        && cur_h == target_h as u32
        && cur_hz == target_hz as u32
        && cur_x == target_x
        && cur_y == target_y
        && cur_orient == target_orient
}

/// Returns the remaining post-detach settle wait if a virtual display was detached less than
/// `cooldown` before `now`.
pub fn post_detach_remaining_cooldown(
    last_detach_at: Option<std::time::Instant>,
    now: std::time::Instant,
    cooldown: std::time::Duration,
) -> Option<std::time::Duration> {
    let detached = last_detach_at?;
    let elapsed = now.saturating_duration_since(detached);
    cooldown.checked_sub(elapsed).filter(|d| !d.is_zero())
}

/// Builds a deduplicated, prioritized display-mode application ladder for `apply_devmode_win32`:
/// 1. Primary best mode at the requested placement (`Corner` / `Right` / `Left`).
/// 2. Placement resilience (`Corner` -> 1px diagonal contact -> flush `Right`; `Left` -> flush
///    `Right` in case negative coordinates are rejected during rotation).
/// 3. Portrait orientation resilience (`DMDO_90` <-> `DMDO_270`, 60Hz rotated fallback, and next
///    enumerated native/safe portrait mode) so tablet `SetOrientation` never stalls on a single
///    driver-rejected mode.
pub fn build_mode_apply_plan(
    modes: &[DisplayModeCandidate],
    norm: VirtualDisplaySpec,
    main_bounds: (i32, i32, i32, i32),
    target_origin: (i32, i32),
    is_virtual: bool,
) -> Vec<ModeApplyStep> {
    let chosen = choose_best_display_mode(modes, norm.width, norm.height, norm.refresh_hz);
    let want_portrait = matches!(norm.orientation, Orientation::Portrait);
    let (req_w, req_h, req_hz, req_orient) = match chosen {
        Some(m) => {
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

    let (pos_x, pos_y) = if is_virtual {
        compute_virtual_placement_origin(main_bounds, req_w, req_h, norm.placement)
    } else {
        target_origin
    };
    let (right_x, right_y) = if is_virtual {
        compute_virtual_placement_origin(main_bounds, req_w, req_h, DisplayPlacement::Right)
    } else {
        target_origin
    };

    let mut plan = Vec::with_capacity(8);
    let mut push_unique = |step: ModeApplyStep| {
        if !plan.contains(&step) {
            plan.push(step);
        }
    };

    // 1. Primary requested mode + placement.
    push_unique(ModeApplyStep {
        width: req_w,
        height: req_h,
        refresh_hz: req_hz,
        pos_x,
        pos_y,
        orientation_raw: req_orient,
    });

    // 2. Placement resilience for strict Win32 GDI/CCD topology validators.
    if is_virtual {
        if matches!(norm.placement, DisplayPlacement::Corner) {
            push_unique(ModeApplyStep {
                width: req_w,
                height: req_h,
                refresh_hz: req_hz,
                pos_x: pos_x.saturating_sub(1),
                pos_y,
                orientation_raw: req_orient,
            });
        }
        if !matches!(norm.placement, DisplayPlacement::Right) {
            push_unique(ModeApplyStep {
                width: req_w,
                height: req_h,
                refresh_hz: req_hz,
                pos_x: right_x,
                pos_y: right_y,
                orientation_raw: req_orient,
            });
        }
    }

    // 3. Portrait orientation resilience: alternate rotation & 60Hz safe rotated/native modes.
    if want_portrait {
        let alt_orient = match req_orient {
            DMDO_90_RAW => Some(DMDO_270_RAW),
            DMDO_270_RAW => Some(DMDO_90_RAW),
            _ => Some(DMDO_90_RAW),
        };
        if let Some(alt) = alt_orient {
            push_unique(ModeApplyStep {
                width: req_w,
                height: req_h,
                refresh_hz: req_hz,
                pos_x: right_x,
                pos_y: right_y,
                orientation_raw: alt,
            });
        }
        if req_hz != 60 {
            push_unique(ModeApplyStep {
                width: req_w,
                height: req_h,
                refresh_hz: 60,
                pos_x: right_x,
                pos_y: right_y,
                orientation_raw: req_orient,
            });
            if let Some(alt) = alt_orient {
                push_unique(ModeApplyStep {
                    width: req_w,
                    height: req_h,
                    refresh_hz: 60,
                    pos_x: right_x,
                    pos_y: right_y,
                    orientation_raw: alt,
                });
            }
        }
        // Fallback to a safe enumerated portrait mode (or 1080p rotated) if custom high-res fails.
        let safe_portrait = modes
            .iter()
            .copied()
            .filter(|m| m.height > m.width && m.width >= 360 && m.height >= 360)
            .filter(|m| m.width != req_w || m.height != req_h || m.refresh_hz != req_hz)
            .min_by_key(|m| {
                let native_pen: u64 = if m.orientation_raw == DMDO_DEFAULT_RAW {
                    0
                } else {
                    1
                };
                let hz_pen = u64::from(m.refresh_hz.abs_diff(60));
                let dist = u64::from(m.width.abs_diff(1080)) + u64::from(m.height.abs_diff(1920));
                (native_pen, hz_pen, dist)
            });
        if let Some(m) = safe_portrait {
            let (sx, sy) = if is_virtual {
                compute_virtual_placement_origin(
                    main_bounds,
                    m.width,
                    m.height,
                    DisplayPlacement::Right,
                )
            } else {
                target_origin
            };
            push_unique(ModeApplyStep {
                width: m.width,
                height: m.height,
                refresh_hz: m.refresh_hz,
                pos_x: sx,
                pos_y: sy,
                orientation_raw: m.orientation_raw,
            });
        }
    }

    plan
}

/// Polls `probe` in bounded intervals until an active virtual display appears with valid dimensions
/// AND passes the caller's live capture-readiness check (`is_ready`).
pub fn poll_until_virtual_monitor_ready_with_check<FProbe, FReady>(
    max_wait: std::time::Duration,
    poll_interval: std::time::Duration,
    mut probe: FProbe,
    mut is_ready: FReady,
) -> Option<MonitorDescriptor>
where
    FProbe: FnMut() -> Vec<MonitorDescriptor>,
    FReady: FnMut(&str) -> bool,
{
    let deadline = std::time::Instant::now() + max_wait;
    let step = poll_interval.max(std::time::Duration::from_millis(5));
    loop {
        let monitors = probe();
        if let Some(vm) = monitors
            .into_iter()
            .find(|m| m.is_virtual && m.width >= 360 && m.height >= 360 && is_ready(&m.device_name))
        {
            return Some(vm);
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return None;
        }
        std::thread::sleep((deadline - now).min(step));
    }
}

/// Polls `probe` in bounded intervals until an active virtual display appears with valid dimensions
/// (IddCx swapchain bring-up after GDI/CCD re-attach typically settles in 100–800ms on Windows 11).
pub fn poll_until_virtual_monitor_ready<F>(
    max_wait: std::time::Duration,
    poll_interval: std::time::Duration,
    probe: F,
) -> Option<MonitorDescriptor>
where
    F: FnMut() -> Vec<MonitorDescriptor>,
{
    poll_until_virtual_monitor_ready_with_check(max_wait, poll_interval, probe, |_| true)
}

/// Polls `probe` in bounded intervals until `device_name` is no longer present in active monitor
/// enumeration, confirming Windows CCD/DWM actually finished detaching the virtual output.
pub fn poll_until_virtual_monitor_detached<F>(
    device_name: &str,
    max_wait: std::time::Duration,
    poll_interval: std::time::Duration,
    mut probe: F,
) -> bool
where
    F: FnMut() -> Vec<MonitorDescriptor>,
{
    let needle = device_name.trim();
    if needle.is_empty() {
        return true;
    }
    let deadline = std::time::Instant::now() + max_wait;
    let step = poll_interval.max(std::time::Duration::from_millis(5));
    loop {
        let still_active = probe()
            .iter()
            .any(|m| m.device_name.eq_ignore_ascii_case(needle));
        if !still_active {
            return true;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep((deadline - now).min(step));
    }
}

/// Idempotent, bounded virtual-display attach reconciler against live OS monitor truth.
///
/// Honors any remaining `post_detach_wait` settle cooldown after a recent disconnect reclaim,
/// accepts an already-online capture-ready virtual display immediately, and otherwise executes up
/// to `max_attempts` bounded re-attach rounds with backoff until live enumeration + `is_ready`
/// confirm the virtual display is truly online and capture-bindable.
pub fn reconcile_virtual_display_attach<FProbe, FReady, FAttach, FSleep>(
    max_attempts: usize,
    post_detach_wait: Option<std::time::Duration>,
    mut probe: FProbe,
    mut is_ready: FReady,
    mut attempt_reattach: FAttach,
    mut sleep: FSleep,
) -> Option<MonitorDescriptor>
where
    FProbe: FnMut() -> Vec<MonitorDescriptor>,
    FReady: FnMut(&str) -> bool,
    FAttach: FnMut(usize) -> Option<MonitorDescriptor>,
    FSleep: FnMut(std::time::Duration),
{
    if let Some(wait) = post_detach_wait
        && !wait.is_zero()
    {
        sleep(wait);
    }

    let find_ready_virtual = |monitors: Vec<MonitorDescriptor>, ready: &mut FReady| {
        monitors
            .into_iter()
            .find(|m| m.is_virtual && m.width >= 360 && m.height >= 360 && ready(&m.device_name))
    };

    if let Some(vm) = find_ready_virtual(probe(), &mut is_ready) {
        return Some(vm);
    }

    let rounds = max_attempts.max(1);
    for attempt in 1..=rounds {
        if let Some(vm) = attempt_reattach(attempt)
            && vm.is_virtual
            && vm.width >= 360
            && vm.height >= 360
            && is_ready(&vm.device_name)
        {
            return Some(vm);
        }
        if let Some(vm) = find_ready_virtual(probe(), &mut is_ready) {
            return Some(vm);
        }
        if attempt < rounds {
            let backoff_ms = (150u64.saturating_mul(attempt as u64)).min(350);
            sleep(std::time::Duration::from_millis(backoff_ms));
        }
    }
    None
}

/// Polls `probe` briefly after `ChangeDisplaySettingsExW` until `device_name` reflects the newly
/// applied `(expected_w, expected_h)`, returning the latest observed descriptor if still settling.
pub fn poll_until_monitor_matches_mode<F>(
    device_name: &str,
    expected_w: u16,
    expected_h: u16,
    max_wait: std::time::Duration,
    poll_interval: std::time::Duration,
    mut probe: F,
) -> Option<MonitorDescriptor>
where
    F: FnMut() -> Vec<MonitorDescriptor>,
{
    let deadline = std::time::Instant::now() + max_wait;
    let step = poll_interval.max(std::time::Duration::from_millis(5));
    let mut latest = None;
    loop {
        let monitors = probe();
        if let Some(m) = monitors
            .into_iter()
            .find(|m| m.device_name.eq_ignore_ascii_case(device_name))
        {
            if m.width == expected_w && m.height == expected_h {
                return Some(m);
            }
            latest = Some(m);
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return latest;
        }
        std::thread::sleep((deadline - now).min(step));
    }
}

#[derive(Default)]
struct ManagerState {
    active_device: Option<String>,
    active_spec: Option<VirtualDisplaySpec>,
    active_driver: VddDriverKind,
    active_is_virtual: bool,
    simulated_only: bool,
    /// Virtual display device owned during this session that should be auto-detached when the
    /// session disconnects, even if the user switched mid-session to a physical display.
    detach_candidate_device: Option<String>,
    /// Last virtual display device name detached by Vela on session disconnect, preferred
    /// for seamless auto-reattach on the next session.
    last_detached_virtual_device: Option<String>,
    /// Timestamp when the most recent virtual display detach completed, used to enforce a brief
    /// settle cooldown so immediate back-to-back reconnects never collide with in-flight PnP/CCD
    /// teardown.
    #[cfg(windows)]
    last_detach_at: Option<std::time::Instant>,
    /// Pre-mutation baselines keyed by normalized uppercase Win32 device name so mutating display B
    /// never overwrites an un-restored pending baseline for display A.
    snapshots: BTreeMap<String, DisplaySnapshot>,
    #[cfg(windows)]
    original_devmodes: BTreeMap<String, windows::Win32::Graphics::Gdi::DEVMODEW>,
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
    auto_detach_virtual_display: AtomicBool,
    state: Mutex<ManagerState>,
    recovery_in_progress: AtomicBool,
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
            auto_detach_virtual_display: AtomicBool::new(true),
            state: Mutex::new(ManagerState::default()),
            recovery_in_progress: AtomicBool::new(false),
        }
    }

    /// Configures whether the virtual display should be auto-detached from Windows display
    /// topology on disconnect / switch back to physical monitor.
    pub fn set_auto_detach_virtual_display(&self, enabled: bool) {
        self.auto_detach_virtual_display
            .store(enabled, Ordering::Relaxed);
    }

    /// Returns whether virtual display auto-detach on disconnect is enabled.
    pub fn auto_detach_virtual_display(&self) -> bool {
        self.auto_detach_virtual_display.load(Ordering::Relaxed)
    }

    /// Returns the last virtual display Win32 device name auto-detached by this manager.
    pub fn last_detached_virtual_device(&self) -> Option<String> {
        self.state
            .lock()
            .ok()
            .and_then(|g| g.last_detached_virtual_device.clone())
    }

    /// Returns whether explicit opt-in physical monitor resizing is permitted.
    pub fn allow_physical_resize(&self) -> bool {
        self.allow_physical_resize
    }

    /// Detects the highest-priority installed IddCx virtual display driver on the host.
    pub fn detected_driver(&self) -> VddDriverKind {
        detect_installed_vdd_driver()
    }

    /// Returns a copy of the saved pre-mutation display snapshot for the active managed display
    /// (or the first retained un-restored snapshot when idle).
    pub fn active_snapshot(&self) -> Option<DisplaySnapshot> {
        let guard = self.state.lock().ok()?;
        if let Some(ref active) = guard.active_device
            && let Some(snap) = guard.snapshots.get(&normalize_device_key(active))
        {
            return Some(snap.clone());
        }
        guard.snapshots.values().next().cloned()
    }

    /// Returns all pre-mutation snapshots currently retained in memory across all mutated devices.
    pub fn pending_snapshots(&self) -> Vec<DisplaySnapshot> {
        self.state
            .lock()
            .map(|g| g.snapshots.values().cloned().collect())
            .unwrap_or_default()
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

        let main_bounds = compute_physical_desktop_bounds(monitors).unwrap_or((0, 0, 1920, 1080));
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
            let dev_key = normalize_device_key(&target.device_name);
            guard
                .snapshots
                .entry(dev_key)
                .or_insert_with(|| DisplaySnapshot {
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
            guard.active_device = Some(target.device_name.clone());
            guard.active_spec = Some(applied_spec);
            guard.active_driver = driver;
            guard.active_is_virtual = is_virtual;
            guard.simulated_only = true;
            if is_virtual {
                guard.detach_candidate_device = Some(target.device_name.clone());
            }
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
    /// and clears active session state. Auto-detaches the virtual display if enabled.
    pub fn restore_and_release(&self) -> bool {
        self.restore_and_release_with_detach(true)
    }

    /// Restores display settings while explicitly controlling whether the virtual display may be
    /// detached from Windows topology (`false` for mid-session target switches or immediate
    /// reconnect handovers; `true` for full session disconnects).
    pub fn restore_and_release_with_detach(&self, allow_detach: bool) -> bool {
        let recovery_path =
            config::vdd_recovery_snapshot_path(crate::service::is_running_as_system());
        self.restore_and_release_detailed_at_with_detach(&recovery_path, allow_detach)
            == Some(SnapshotRestoreStatus::Complete)
    }

    /// Detailed variant of [`restore_and_release`] distinguishing `None` (nothing to restore),
    /// `Complete`, `Partial`, and `Failed`.
    pub fn restore_and_release_detailed_at(
        &self,
        recovery_path: &Path,
    ) -> Option<SnapshotRestoreStatus> {
        self.restore_and_release_detailed_at_with_detach(recovery_path, true)
    }

    /// Detailed variant of [`restore_and_release_with_detach`].
    pub fn restore_and_release_detailed_at_with_detach(
        &self,
        recovery_path: &Path,
        allow_detach: bool,
    ) -> Option<SnapshotRestoreStatus> {
        let _op_guard = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(mut guard) = self.state.lock() else {
            return None;
        };
        let snapshots = std::mem::take(&mut guard.snapshots);
        let simulated = guard.simulated_only;
        if guard.active_is_virtual
            && let Some(ref dev) = guard.active_device
        {
            guard.detach_candidate_device = Some(dev.clone());
        }
        let detach_candidate = if allow_detach {
            guard.detach_candidate_device.take()
        } else {
            None
        };
        #[cfg(windows)]
        let mut saved_devmodes = std::mem::take(&mut guard.original_devmodes);

        guard.active_device = None;
        guard.active_spec = None;
        guard.active_driver = VddDriverKind::None;
        guard.active_is_virtual = false;
        guard.simulated_only = false;
        drop(guard);

        if snapshots.is_empty() {
            #[cfg(windows)]
            if !simulated
                && allow_detach
                && self.auto_detach_virtual_display()
                && let Some(ref dev_name) = detach_candidate
            {
                let _ = self.try_auto_detach_win32(dev_name);
            }
            #[cfg(not(windows))]
            let _ = detach_candidate;
            return None;
        }

        if simulated {
            return Some(SnapshotRestoreStatus::Complete);
        }

        // When disconnecting with auto-detach enabled, detach the managed virtual display ONCE
        // instead of executing `restore_devmode_win32` immediately followed by `detach_virtual_display_win32`
        // (which previously triggered two back-to-back full Windows desktop/DWM topology resets).
        #[cfg(windows)]
        let detached_device_key: Option<String> = if allow_detach
            && self.auto_detach_virtual_display()
            && let Some(ref dev_name) = detach_candidate
            && self.try_auto_detach_win32(dev_name)
        {
            Some(normalize_device_key(dev_name))
        } else {
            None
        };

        let mut remaining_snaps = BTreeMap::new();
        #[cfg(windows)]
        let mut remaining_devmodes = BTreeMap::new();
        let mut any_mode_restored = false;
        let mut any_dpi_restored = false;
        let mut any_completed = false;

        for (key, snap) in snapshots {
            #[cfg(windows)]
            if detached_device_key.as_deref() == Some(key.as_str()) {
                remove_recovery_snapshot_device_at(recovery_path, &snap.device_name);
                any_completed = true;
                any_mode_restored |= snap.needs_mode_restore();
                any_dpi_restored |= snap.needs_dpi_restore();
                continue;
            }
            #[cfg(windows)]
            let saved_devmode = saved_devmodes.remove(&key);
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
                    any_completed = true;
                    any_mode_restored |= snap.needs_mode_restore();
                    any_dpi_restored |= snap.needs_dpi_restore();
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
                    any_mode_restored |= mode_restored;
                    any_dpi_restored |= dpi_restored;
                    warn!(
                        "Partially restored Windows display '{}' (mode_restored={mode_restored}, dpi_restored={dpi_restored}); keeping pending recovery snapshot for retry",
                        snap.device_name
                    );
                    if let Some(rem) = attempt.remaining {
                        #[cfg(windows)]
                        if rem.needs_mode_restore()
                            && let Some(dm) = saved_devmode
                        {
                            remaining_devmodes.insert(key.clone(), dm);
                        }
                        remaining_snaps.insert(key, rem);
                    }
                }
                SnapshotRestoreStatus::Failed => {
                    warn!(
                        "Failed to restore Windows display '{}'; keeping recovery snapshot intact for retry",
                        snap.device_name
                    );
                    if let Some(rem) = attempt.remaining {
                        #[cfg(windows)]
                        if rem.needs_mode_restore()
                            && let Some(dm) = saved_devmode
                        {
                            remaining_devmodes.insert(key.clone(), dm);
                        }
                        remaining_snaps.insert(key, rem);
                    }
                }
            }
        }

        let has_remaining = !remaining_snaps.is_empty();
        if has_remaining && let Ok(mut guard) = self.state.lock() {
            for (k, v) in remaining_snaps {
                guard.snapshots.entry(k).or_insert(v);
            }
            #[cfg(windows)]
            for (k, dm) in remaining_devmodes {
                guard.original_devmodes.entry(k).or_insert(dm);
            }
        }

        let status = if !has_remaining {
            SnapshotRestoreStatus::Complete
        } else if any_mode_restored || any_dpi_restored || any_completed {
            SnapshotRestoreStatus::Partial {
                mode_restored: any_mode_restored,
                dpi_restored: any_dpi_restored,
            }
        } else {
            SnapshotRestoreStatus::Failed
        };

        Some(status)
    }

    #[cfg(windows)]
    fn try_auto_detach_win32(&self, dev_name: &str) -> bool {
        let live_monitors = enumerate_monitors();
        if !can_safely_detach_virtual_display(dev_name, &live_monitors) {
            info!(
                "Skipping virtual display auto-detach for '{}': safety invariant not met (active_monitors={})",
                dev_name,
                live_monitors.len()
            );
            return false;
        }

        // Prefer modern CCD SetDisplayConfig detach FIRST so Windows keeps the user's extended
        // topology in its DisplayConfig database and does NOT poison the GDI video registry with
        // a 0x0 disabled mode; fall back to legacy GDI detach only if CCD declines/fails.
        let mut detached = match windows_impl::detach_virtual_display_ccd_win32(dev_name) {
            Ok(true) => {
                info!(
                    "Auto-detached Windows virtual display '{}' via CCD SetDisplayConfig",
                    dev_name
                );
                true
            }
            Ok(false) => {
                info!(
                    "CCD detach found no removable active path for '{}'; falling back to GDI ChangeDisplaySettingsExW",
                    dev_name
                );
                false
            }
            Err(code) => {
                warn!(
                    "CCD SetDisplayConfig detach failed for '{}' (code={code}); falling back to GDI ChangeDisplaySettingsExW",
                    dev_name
                );
                false
            }
        };

        if !detached {
            match windows_impl::detach_virtual_display_win32(dev_name) {
                Ok(()) => {
                    info!(
                        "Auto-detached Windows virtual display '{}' via GDI ChangeDisplaySettingsExW",
                        dev_name
                    );
                    detached = true;
                }
                Err(code) => {
                    warn!(
                        "Failed to auto-detach Windows virtual display '{}': ChangeDisplaySettingsExW returned {} ({})",
                        dev_name,
                        code,
                        disp_change_code_name(code)
                    );
                }
            }
        }

        if !detached {
            return false;
        }

        // Verify detach end-state against live OS enumeration so a rapid reconnect never binds to
        // a half-detached phantom display that disappears 100ms later.
        let confirmed_gone = poll_until_virtual_monitor_detached(
            dev_name,
            DETACH_SETTLE_MAX_WAIT,
            std::time::Duration::from_millis(40),
            enumerate_monitors,
        );
        if !confirmed_gone {
            warn!(
                "Virtual display '{}' remained visible in EnumDisplayDevicesW after {}ms detach settle wait",
                dev_name,
                DETACH_SETTLE_MAX_WAIT.as_millis()
            );
        }
        if let Ok(mut guard) = self.state.lock() {
            guard.last_detached_virtual_device = Some(dev_name.to_string());
            guard.last_detach_at = Some(std::time::Instant::now());
        }
        true
    }

    /// Retries any pending orphaned recovery snapshots upon a `WM_DISPLAYCHANGE` notification
    /// (e.g. a previously detached display just reattached), while skipping any display currently
    /// owned by an active remote session and guarding against re-entrant `WM_DISPLAYCHANGE`.
    ///
    /// Uses non-blocking `op_lock.try_lock()` so `WM_DISPLAYCHANGE` messages triggered synchronously
    /// or asynchronously by Vela's own `ensure_display` / `set_placement` / `restore_and_release`
    /// never deadlock the Win32 GUI thread and NEVER self-sabotage an in-flight display mutation
    /// before `active_device` is committed.
    pub fn retry_pending_recovery_on_display_change(&self) -> Option<SnapshotRestoreStatus> {
        let Ok(_op_guard) = self.op_lock.try_lock() else {
            return None;
        };
        if self
            .recovery_in_progress
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return None;
        }
        struct ResetFlag<'a>(&'a AtomicBool);
        impl Drop for ResetFlag<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _guard = ResetFlag(&self.recovery_in_progress);

        let active_dev = self.active_device_name();
        let status = recover_orphaned_snapshot_detailed_excluding(active_dev.as_deref());

        // Prune any non-active in-memory snapshots that have now been cleared from disk.
        if status.is_some() {
            let recovery_path =
                config::vdd_recovery_snapshot_path(crate::service::is_running_as_system());
            let disk_snaps = load_recovery_snapshots_from(&recovery_path);
            let active_key = active_dev.as_deref().map(normalize_device_key);
            if let Ok(mut state_guard) = self.state.lock() {
                let mut completed_keys = Vec::new();
                for (k, v) in &mut state_guard.snapshots {
                    if active_key.as_deref() == Some(k.as_str()) {
                        continue;
                    }
                    if let Some(updated) = disk_snaps.get(k) {
                        *v = updated.clone();
                    } else {
                        completed_keys.push(k.clone());
                    }
                }
                for k in completed_keys {
                    state_guard.snapshots.remove(&k);
                    #[cfg(windows)]
                    state_guard.original_devmodes.remove(&k);
                }
            }
        }

        status
    }

    #[cfg(test)]
    fn restore_and_release_with_ops<FMode, FDpi>(
        &self,
        recovery_path: &Path,
        mut restore_mode: FMode,
        mut restore_dpi: FDpi,
    ) -> Option<SnapshotRestoreStatus>
    where
        FMode: FnMut(&DisplaySnapshot) -> Result<(), i32>,
        FDpi: FnMut(&DisplaySnapshot, i32) -> bool,
    {
        let _op_guard = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(mut guard) = self.state.lock() else {
            return None;
        };
        let snapshots = std::mem::take(&mut guard.snapshots);
        guard.active_device = None;
        guard.active_spec = None;
        guard.active_driver = VddDriverKind::None;
        guard.active_is_virtual = false;
        guard.simulated_only = false;
        drop(guard);

        if snapshots.is_empty() {
            return None;
        }

        let mut remaining_snaps = BTreeMap::new();
        let mut any_mode_restored = false;
        let mut any_dpi_restored = false;
        let mut any_completed = false;

        for (key, snapshot) in snapshots {
            let attempt = execute_snapshot_restore_at(
                recovery_path,
                &snapshot,
                &mut restore_mode,
                &mut restore_dpi,
            );
            match attempt.status {
                SnapshotRestoreStatus::Complete => {
                    any_completed = true;
                    any_mode_restored |= snapshot.needs_mode_restore();
                    any_dpi_restored |= snapshot.needs_dpi_restore();
                }
                SnapshotRestoreStatus::Partial {
                    mode_restored,
                    dpi_restored,
                } => {
                    any_mode_restored |= mode_restored;
                    any_dpi_restored |= dpi_restored;
                }
                SnapshotRestoreStatus::Failed => {}
            }
            if let Some(rem) = attempt.remaining {
                remaining_snaps.insert(key, rem);
            }
        }

        let has_remaining = !remaining_snaps.is_empty();
        if has_remaining && let Ok(mut guard) = self.state.lock() {
            for (k, v) in remaining_snaps {
                guard.snapshots.entry(k).or_insert(v);
            }
        }

        let status = if !has_remaining {
            SnapshotRestoreStatus::Complete
        } else if any_mode_restored || any_dpi_restored || any_completed {
            SnapshotRestoreStatus::Partial {
                mode_restored: any_mode_restored,
                dpi_restored: any_dpi_restored,
            }
        } else {
            SnapshotRestoreStatus::Failed
        };
        Some(status)
    }

    #[cfg(windows)]
    fn ensure_display_win32_locked(&self, norm: VirtualDisplaySpec) -> VirtualDisplayResult {
        let mut monitors = enumerate_monitors();
        let driver = detect_installed_vdd_driver();
        let mut primary = find_primary_monitor(&monitors);
        let mut virtual_mon = monitors
            .iter()
            .find(|m| {
                m.is_virtual
                    && m.width >= 360
                    && m.height >= 360
                    && crate::display::is_monitor_capture_ready(&m.device_name)
            })
            .cloned();

        let (preferred_dev, last_detach_at) = self
            .state
            .lock()
            .map(|g| (g.last_detached_virtual_device.clone(), g.last_detach_at))
            .unwrap_or((None, None));

        info!(
            "ensure_display_win32: req={}x{}@{}Hz orient={:?} scale={}x placement={:?} driver={:?} active_monitors={} has_ready_virtual={} preferred_dev={:?}",
            norm.width,
            norm.height,
            norm.refresh_hz,
            norm.orientation,
            norm.scale,
            norm.placement,
            driver,
            monitors.len(),
            virtual_mon.is_some(),
            preferred_dev
        );

        // If no capture-ready virtual monitor is currently online while a supported VDD driver is
        // installed (e.g. previously auto-detached on disconnect, or Windows PnP/CCD still settling
        // after a recent teardown), run the bounded idempotent attach reconciler:
        // 1. Honor any remaining post-detach settle cooldown so reconnect never races teardown.
        // 2. Try modern Windows CCD SetDisplayConfig (ranked candidate virtual paths with auto-mode
        //    negotiation, then preserved modes, then clean SDC_TOPOLOGY_EXTEND | SDC_APPLY).
        // 3. Fall back to legacy GDI ChangeDisplaySettingsExW seeded from an enumerated mode.
        // 4. Verify live OS end-state (`enumerate_monitors` + live `HMONITOR` capture readiness).
        if virtual_mon.is_none() && driver.is_available() {
            let post_detach_wait = post_detach_remaining_cooldown(
                last_detach_at,
                std::time::Instant::now(),
                POST_DETACH_SETTLE_COOLDOWN,
            );
            if let Some(wait) = post_detach_wait {
                info!(
                    "Waiting {}ms post-detach settle cooldown before reconciling virtual display",
                    wait.as_millis()
                );
            }

            virtual_mon = reconcile_virtual_display_attach(
                REATTACH_MAX_ATTEMPTS,
                post_detach_wait,
                enumerate_monitors,
                crate::display::is_monitor_capture_ready,
                |attempt| {
                    info!(
                        "VDD attach reconciliation attempt {attempt}/{REATTACH_MAX_ATTEMPTS} (driver={:?}, preferred={:?})",
                        driver, preferred_dev
                    );

                    // 1. Modern CCD targeted re-attach FIRST (native WDDM/IddCx path on Win10/11).
                    match windows_impl::reattach_virtual_display_ccd_win32(preferred_dev.as_deref())
                    {
                        Ok(true) => {
                            if let Some(vm) = poll_until_virtual_monitor_ready_with_check(
                                std::time::Duration::from_millis(1200),
                                std::time::Duration::from_millis(50),
                                enumerate_monitors,
                                crate::display::is_monitor_capture_ready,
                            ) {
                                info!(
                                    "CCD SetDisplayConfig brought virtual display '{}' online ({}x{}@{}Hz) on attempt {attempt}",
                                    vm.device_name, vm.width, vm.height, vm.refresh_hz
                                );
                                return Some(vm);
                            }
                            warn!(
                                "CCD SetDisplayConfig succeeded on attempt {attempt} but no capture-ready virtual monitor surfaced within 1200ms"
                            );
                        }
                        Ok(false) => {
                            info!(
                                "CCD SetDisplayConfig found no inactive virtual paths on attempt {attempt}; trying GDI reattach"
                            );
                        }
                        Err(code) => {
                            warn!(
                                "CCD SetDisplayConfig re-attach failed on attempt {attempt} with Win32 status {code}; trying GDI reattach"
                            );
                        }
                    }

                    // 2. GDI ChangeDisplaySettingsExW fallback for drivers that expose an inactive
                    //    GDI adapter node without an active CCD target path.
                    let live_mons = enumerate_monitors();
                    let main_bounds =
                        compute_physical_desktop_bounds(&live_mons).unwrap_or((0, 0, 1920, 1080));
                    if let Some(detached_dev) =
                        windows_impl::find_detached_virtual_device_win32(preferred_dev.as_deref())
                    {
                        let detached_modes = windows_impl::enumerate_modes_win32(&detached_dev);
                        let (safe_w, safe_h, safe_hz) =
                            choose_safe_reattach_dimensions(&detached_modes);
                        let (attach_x, attach_y) = compute_virtual_placement_origin(
                            main_bounds,
                            safe_w,
                            safe_h,
                            DisplayPlacement::Right,
                        );
                        info!(
                            "Attempting GDI auto-reattach for '{}' at ({}, {}) {}x{}@{}Hz (attempt {attempt})",
                            detached_dev, attach_x, attach_y, safe_w, safe_h, safe_hz
                        );
                        match windows_impl::reattach_virtual_display_win32(
                            &detached_dev,
                            safe_w,
                            safe_h,
                            safe_hz,
                            attach_x,
                            attach_y,
                        ) {
                            Ok(()) => {
                                if let Some(vm) = poll_until_virtual_monitor_ready_with_check(
                                    std::time::Duration::from_millis(800),
                                    std::time::Duration::from_millis(50),
                                    enumerate_monitors,
                                    crate::display::is_monitor_capture_ready,
                                ) {
                                    info!(
                                        "GDI auto-reattached Windows virtual display '{}' ({}x{}@{}Hz) on attempt {attempt}",
                                        vm.device_name, vm.width, vm.height, vm.refresh_hz
                                    );
                                    return Some(vm);
                                }
                                warn!(
                                    "GDI auto-reattach returned success for '{}' on attempt {attempt} but monitor was not capture-ready within 800ms",
                                    detached_dev
                                );
                            }
                            Err(code) => {
                                warn!(
                                    "GDI auto-reattach failed for '{}' on attempt {attempt}: ChangeDisplaySettingsExW returned {} ({})",
                                    detached_dev,
                                    code,
                                    disp_change_code_name(code)
                                );
                            }
                        }
                    }
                    None
                },
                std::thread::sleep,
            );

            if virtual_mon.is_some() {
                if let Ok(mut guard) = self.state.lock() {
                    guard.last_detached_virtual_device = None;
                    guard.last_detach_at = None;
                }
                monitors = enumerate_monitors();
                primary = find_primary_monitor(&monitors);
                virtual_mon = monitors
                    .iter()
                    .find(|m| {
                        m.is_virtual
                            && m.width >= 360
                            && m.height >= 360
                            && crate::display::is_monitor_capture_ready(&m.device_name)
                    })
                    .cloned()
                    .or(virtual_mon);
            }
        }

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
                            "{} detected, but no capture-ready virtual monitor could be attached",
                            driver.display_name()
                        )
                    } else {
                        format!("no Windows virtual display driver installed (see {VDD_GUIDE_URL})")
                    },
                };
            }
        };

        // Snapshot original DEVMODEW & DPI scale before the first mutation of this target,
        // and persist per-device to disk for crash/power-loss recovery on next boot.
        // If a prior un-restored recovery snapshot for the SAME device already exists on disk or
        // in memory (e.g. previous restore failed while monitor was detached), preserve that true
        // pre-session baseline rather than overwriting it with a stuck session resolution, while
        // NEVER clobbering pending snapshots for any other display device.
        {
            let recovery_path =
                config::vdd_recovery_snapshot_path(crate::service::is_running_as_system());
            let dev_key = normalize_device_key(&target.device_name);
            if let Ok(mut guard) = self.state.lock() {
                if let Some(existing) = guard.snapshots.get_mut(&dev_key) {
                    existing.pending_mode_restore = true;
                    existing.pending_dpi_restore = existing.dpi_scale_rel.is_some();
                    let _ = save_recovery_snapshot_to(&recovery_path, existing);
                } else if let Some(mut persisted) =
                    load_recovery_snapshots_from(&recovery_path).remove(&dev_key)
                    && persisted.has_pending_restore()
                {
                    persisted.pending_mode_restore = true;
                    persisted.pending_dpi_restore = persisted.dpi_scale_rel.is_some();
                    let _ = save_recovery_snapshot_to(&recovery_path, &persisted);
                    guard.snapshots.insert(dev_key, persisted);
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
                    guard.original_devmodes.insert(dev_key.clone(), orig_dm);
                    guard.snapshots.insert(dev_key, orig_snap);
                }
            }
        }

        let modes = windows_impl::enumerate_modes_win32(&target.device_name);
        let main_bounds = compute_physical_desktop_bounds(&monitors).unwrap_or((0, 0, 1920, 1080));
        let apply_plan = build_mode_apply_plan(
            &modes,
            norm,
            main_bounds,
            (target.left, target.top),
            is_virtual,
        );
        info!(
            "VDD mode selection for '{}': enumerated={} modes, requested={}x{}@{}Hz ({:?}), plan_steps={}, primary={:?}",
            target.device_name,
            modes.len(),
            norm.width,
            norm.height,
            norm.refresh_hz,
            norm.orientation,
            apply_plan.len(),
            apply_plan.first()
        );

        let mut applied_step: Option<ModeApplyStep> = None;
        let mut last_err_code: Option<i32> = None;
        for (idx, step) in apply_plan.iter().copied().enumerate() {
            match windows_impl::apply_devmode_win32(
                &target.device_name,
                step.width,
                step.height,
                step.refresh_hz,
                step.pos_x,
                step.pos_y,
                step.orientation_raw,
            ) {
                Ok(()) => {
                    if idx > 0 {
                        info!(
                            "VDD mode fallback step #{} succeeded for '{}': {}x{}@{}Hz orient={} at ({}, {})",
                            idx + 1,
                            target.device_name,
                            step.width,
                            step.height,
                            step.refresh_hz,
                            step.orientation_raw,
                            step.pos_x,
                            step.pos_y
                        );
                    }
                    applied_step = Some(step);
                    break;
                }
                Err(code) => {
                    last_err_code = Some(code);
                    warn!(
                        "ChangeDisplaySettingsExW step #{}/{} failed for '{}' ({}x{}@{}Hz orient={} at ({}, {}), code={} [{}])",
                        idx + 1,
                        apply_plan.len(),
                        target.device_name,
                        step.width,
                        step.height,
                        step.refresh_hz,
                        step.orientation_raw,
                        step.pos_x,
                        step.pos_y,
                        code,
                        disp_change_code_name(code)
                    );
                }
            }
        }
        if applied_step.is_none()
            && let Some(code) = last_err_code
        {
            warn!(
                "All {} ChangeDisplaySettingsExW mode steps failed for '{}' (last code={} [{}]); verifying live monitor state",
                apply_plan.len(),
                target.device_name,
                code,
                disp_change_code_name(code)
            );
        }

        // Apply per-monitor DPI scaling via CCD `DisplayConfigSetDeviceInfo` (best-effort).
        let dpi_applied = windows_impl::apply_dpi_scale_win32(&target.device_name, norm.scale);

        // Verify LIVE OS end-state after applying changes: NEVER fabricate a phantom VirtualActive
        // descriptor when the virtual monitor vanished or lost capture readiness mid-transition!
        let mut final_monitor_opt = if let Some(step) = applied_step {
            poll_until_monitor_matches_mode(
                &target.device_name,
                step.width,
                step.height,
                std::time::Duration::from_millis(400),
                std::time::Duration::from_millis(30),
                enumerate_monitors,
            )
        } else {
            enumerate_monitors()
                .into_iter()
                .find(|m| m.device_name.eq_ignore_ascii_case(&target.device_name))
        };

        if is_virtual {
            let target_ready = final_monitor_opt.as_ref().is_some_and(|m| {
                m.is_virtual
                    && m.width >= 360
                    && m.height >= 360
                    && crate::display::is_monitor_capture_ready(&m.device_name)
            });
            if !target_ready {
                final_monitor_opt = poll_until_virtual_monitor_ready_with_check(
                    std::time::Duration::from_millis(450),
                    std::time::Duration::from_millis(45),
                    enumerate_monitors,
                    crate::display::is_monitor_capture_ready,
                );
            }
        }

        let Some(final_monitor) = final_monitor_opt else {
            let live_monitors = enumerate_monitors();
            let live_primary = find_primary_monitor(&live_monitors).or(primary);
            warn!(
                "Live OS verification found '{}' offline/not capture-ready after mode apply; falling back honestly to physical display",
                target.device_name
            );
            if is_virtual {
                let recovery_path =
                    config::vdd_recovery_snapshot_path(crate::service::is_running_as_system());
                let dev_key = normalize_device_key(&target.device_name);
                if let Ok(mut guard) = self.state.lock() {
                    if guard
                        .active_device
                        .as_deref()
                        .is_some_and(|d| d.eq_ignore_ascii_case(&target.device_name))
                    {
                        guard.active_device = None;
                        guard.active_spec = None;
                        guard.active_is_virtual = false;
                    }
                    guard.snapshots.remove(&dev_key);
                    guard.original_devmodes.remove(&dev_key);
                }
                remove_recovery_snapshot_device_at(&recovery_path, &target.device_name);
            }
            return VirtualDisplayResult::FallbackPhysical {
                driver_detected: driver,
                monitor: live_primary,
                reason: format!(
                    "virtual display '{}' went offline during configuration; fell back safely to physical monitor",
                    target.device_name
                ),
            };
        };

        // Always report the actual OS monitor DPI readback (`final_monitor.scale`), never lying
        // with `norm.scale` when CCD clamped `desired_rel` to `max_scale_rel`.
        let applied_spec = build_applied_display_spec(&final_monitor, norm.placement);

        if let Ok(mut guard) = self.state.lock() {
            guard.active_device = Some(final_monitor.device_name.clone());
            guard.active_spec = Some(applied_spec);
            guard.active_driver = driver;
            guard.active_is_virtual = is_virtual;
            guard.simulated_only = false;
            if is_virtual {
                guard.detach_candidate_device = Some(final_monitor.device_name.clone());
            }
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
        CcdVirtualPathCandidate, DISPLAY_CLASS_REGISTRY_SUBKEY, DisplayModeCandidate,
        DisplaySnapshot, SUDOVDA_REGISTRY_SUBKEY, VddDriverKind, compute_relative_dpi_scale_step,
        detect_driver_kind, devmode_already_matches, disp_change_code_name,
        rank_ccd_virtual_path_candidates,
    };
    use crate::display::is_virtual_display_adapter;
    use tracing::{info, warn};
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_ADAPTER_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE, DISPLAYCONFIG_MODE_INFO,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME,
        DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo, GetDisplayConfigBufferSizes,
        QDC_ALL_PATHS, QDC_ONLY_ACTIVE_PATHS, QUERY_DISPLAY_CONFIG_FLAGS, QueryDisplayConfig,
        SDC_ALLOW_CHANGES, SDC_APPLY, SDC_TOPOLOGY_EXTEND, SDC_USE_SUPPLIED_DISPLAY_CONFIG,
        SetDisplayConfig,
    };
    use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID, POINTL};
    use windows::Win32::Graphics::Gdi::{
        CDS_NORESET, CDS_TYPE, CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW,
        DEVMODE_DISPLAY_ORIENTATION, DEVMODEW, DISP_CHANGE_SUCCESSFUL,
        DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICEW, DM_BITSPERPEL, DM_DISPLAYFREQUENCY,
        DM_DISPLAYORIENTATION, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION, EDS_ROTATEDMODE,
        ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS, ENUM_DISPLAY_SETTINGS_MODE,
        ENUM_REGISTRY_SETTINGS, EnumDisplayDevicesW, EnumDisplaySettingsExW,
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

        let cur_pos = unsafe { dm.Anonymous1.Anonymous2.dmPosition };
        let cur_orient = unsafe { dm.Anonymous1.Anonymous2.dmDisplayOrientation.0 };
        if devmode_already_matches(
            dm.dmPelsWidth,
            dm.dmPelsHeight,
            dm.dmDisplayFrequency,
            cur_pos.x,
            cur_pos.y,
            cur_orient,
            width,
            height,
            refresh_hz,
            pos_x,
            pos_y,
            orientation_raw,
        ) {
            info!(
                "Display '{}' already matches requested mode {}x{}@{}Hz orient={} at ({}, {}); skipping redundant ChangeDisplaySettingsExW",
                device_name, width, height, refresh_hz, orientation_raw, pos_x, pos_y
            );
            return Ok(());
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

        // 1. Try direct dynamic mode-set FIRST (`CDS_TYPE(0)` without `CDS_UPDATEREGISTRY`) so
        //    portrait <-> landscape rotations avoid Explorer/Shell registry reload stalls.
        //    Note: MSDN forbids standalone `CDS_NORESET` without `CDS_UPDATEREGISTRY`.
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
            info!(
                "ChangeDisplaySettingsExW dynamic direct succeeded for '{}' ({}x{}@{}Hz orient={})",
                device_name, width, height, refresh_hz, orientation_raw
            );
            return Ok(());
        }
        warn!(
            "ChangeDisplaySettingsExW dynamic direct failed for '{}' ({}x{}@{}Hz orient={}): code={} ({}); falling back to registry commit",
            device_name,
            width,
            height,
            refresh_hz,
            orientation_raw,
            dyn_direct.0,
            disp_change_code_name(dyn_direct.0)
        );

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
            warn!(
                "ChangeDisplaySettingsExW registry stage failed for '{}' ({}x{}@{}Hz orient={}): code={} ({})",
                device_name,
                width,
                height,
                refresh_hz,
                orientation_raw,
                staged.0,
                disp_change_code_name(staged.0)
            );
            return Err(staged.0);
        }

        let committed =
            unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
        if committed != DISP_CHANGE_SUCCESSFUL {
            warn!(
                "ChangeDisplaySettingsExW registry commit failed for '{}' ({}x{}@{}Hz orient={}): code={} ({})",
                device_name,
                width,
                height,
                refresh_hz,
                orientation_raw,
                committed.0,
                disp_change_code_name(committed.0)
            );
            return Err(committed.0);
        }
        info!(
            "ChangeDisplaySettingsExW registry staged+commit succeeded for '{}' ({}x{}@{}Hz orient={})",
            device_name, width, height, refresh_hz, orientation_raw
        );
        Ok(())
    }

    /// Returns `true` if `device_name` (e.g. `\\.\DISPLAY15`) currently exists in Windows display
    /// adapter enumeration — regardless of whether the adapter is attached to the desktop or
    /// detached/inactive.
    ///
    /// Fails closed (`true`) if `EnumDisplayDevicesW` returns zero adapters (e.g. Session 0 or a
    /// transient GPU driver reset) so valid recovery snapshots are never mistakenly pruned.
    pub fn device_exists_in_display_adapters_win32(device_name: &str) -> bool {
        let needle = device_name.trim();
        if needle.is_empty() {
            return false;
        }
        let mut enumerated_any = false;
        let mut idx = 0u32;
        while idx < 256 {
            let mut dd = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            let ok = unsafe { EnumDisplayDevicesW(PCWSTR::null(), idx, &mut dd, 0).as_bool() };
            if !ok {
                break;
            }
            enumerated_any = true;
            idx += 1;
            let dev_name = utf16_z_to_string(&dd.DeviceName);
            if dev_name.eq_ignore_ascii_case(needle) {
                return true;
            }
        }
        !enumerated_any
    }

    /// Scans `EnumDisplayDevicesW` for an inactive/detached virtual display adapter whose
    /// `StateFlags` lacks `DISPLAY_DEVICE_ATTACHED_TO_DESKTOP`, preferring `preferred` when it
    /// matches a detached virtual adapter or choosing the highest-priority detected VDD driver.
    pub fn find_detached_virtual_device_win32(preferred: Option<&str>) -> Option<String> {
        let pref = preferred.map(str::trim).filter(|s| !s.is_empty());
        let mut best: Option<(u8, String)> = None;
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

            if (dd.StateFlags.0 & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP.0) != 0 {
                continue;
            }

            let dev_name = utf16_z_to_string(&dd.DeviceName);
            if dev_name.is_empty() {
                continue;
            }
            let adapter_str = utf16_z_to_string(&dd.DeviceString);
            let device_id = utf16_z_to_string(&dd.DeviceID);
            let mut kind = detect_driver_kind(&adapter_str, &device_id);
            let mut is_virt =
                kind.is_available() || is_virtual_display_adapter(&adapter_str, &device_id);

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
                let mon_kind = detect_driver_kind(&mon_str, &mon_id);
                if mon_kind.priority() > kind.priority() {
                    kind = mon_kind;
                }
                if mon_kind.is_available() || is_virtual_display_adapter(&mon_str, &mon_id) {
                    is_virt = true;
                }
            }

            if !is_virt {
                continue;
            }
            if let Some(p) = pref
                && dev_name.eq_ignore_ascii_case(p)
            {
                return Some(dev_name);
            }
            let prio = kind.priority();
            if best.as_ref().is_none_or(|(best_p, _)| prio > *best_p) {
                best = Some((prio, dev_name));
            }
        }

        best.map(|(_, dev)| dev)
    }

    /// Detaches a non-primary virtual display from the Windows desktop topology via documented
    /// Win32 GDI `ChangeDisplaySettingsExW` (`dmPelsWidth = 0`, `dmPelsHeight = 0`).
    pub fn detach_virtual_display_win32(device_name: &str) -> Result<(), i32> {
        let dev_w = to_wide_null(device_name);
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            dmPelsWidth: 0,
            dmPelsHeight: 0,
            dmFields: DM_PELSWIDTH | DM_PELSHEIGHT | DM_POSITION,
            ..Default::default()
        };
        dm.Anonymous1.Anonymous2.dmPosition = POINTL { x: 0, y: 0 };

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

    /// Re-attaches a previously detached virtual display adapter to the Windows desktop topology
    /// at `(pos_x, pos_y)` with valid color depth, refresh rate, and unrotated orientation.
    pub fn reattach_virtual_display_win32(
        device_name: &str,
        width: u16,
        height: u16,
        refresh_hz: u16,
        pos_x: i32,
        pos_y: i32,
    ) -> Result<(), i32> {
        let dev_w = to_wide_null(device_name);
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        // Seed DEVMODEW from the driver's first enumerated valid mode BEFORE registry settings so
        // a previously GDI-detached `0x0` registry entry never poisons re-attach defaults.
        let seeded = unsafe {
            EnumDisplaySettingsExW(
                PCWSTR::from_raw(dev_w.as_ptr()),
                ENUM_DISPLAY_SETTINGS_MODE(0),
                &mut dm,
                ENUM_DISPLAY_SETTINGS_FLAGS(0),
            )
            .as_bool()
        } || (unsafe {
            EnumDisplaySettingsExW(
                PCWSTR::from_raw(dev_w.as_ptr()),
                ENUM_REGISTRY_SETTINGS,
                &mut dm,
                ENUM_DISPLAY_SETTINGS_FLAGS(0),
            )
            .as_bool()
        } && dm.dmPelsWidth >= 360
            && dm.dmPelsHeight >= 360);
        if !seeded {
            dm = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
        }
        dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        dm.dmBitsPerPel = dm.dmBitsPerPel.max(32);
        dm.dmPelsWidth = u32::from(width);
        dm.dmPelsHeight = u32::from(height);
        dm.dmDisplayFrequency = u32::from(refresh_hz.clamp(24, 240));
        dm.Anonymous1.Anonymous2.dmPosition = POINTL { x: pos_x, y: pos_y };
        dm.Anonymous1.Anonymous2.dmDisplayOrientation = DEVMODE_DISPLAY_ORIENTATION(0);
        dm.dmFields = DM_PELSWIDTH
            | DM_PELSHEIGHT
            | DM_BITSPERPEL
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

    const DISPLAYCONFIG_PATH_ACTIVE: u32 = 0x0000_0001;
    const DISPLAYCONFIG_PATH_MODE_IDX_INVALID: u32 = 0xFFFF_FFFF;

    /// Queries Windows CCD paths and modes with the documented `ERROR_INSUFFICIENT_BUFFER` retry
    /// loop so concurrent topology transitions never cause transient query failures.
    fn query_display_config_win32(
        flags: QUERY_DISPLAY_CONFIG_FLAGS,
    ) -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>), i32> {
        for _ in 0..4 {
            let mut path_count = 0u32;
            let mut mode_count = 0u32;
            let sz_err =
                unsafe { GetDisplayConfigBufferSizes(flags, &mut path_count, &mut mode_count) };
            if sz_err != ERROR_SUCCESS {
                return Err(sz_err.0 as i32);
            }
            if path_count == 0 {
                return Ok((Vec::new(), Vec::new()));
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
            let q_err = unsafe {
                QueryDisplayConfig(
                    flags,
                    &mut path_count,
                    paths.as_mut_ptr(),
                    &mut mode_count,
                    modes.as_mut_ptr(),
                    None,
                )
            };
            if q_err == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            if q_err != ERROR_SUCCESS {
                return Err(q_err.0 as i32);
            }
            paths.truncate(path_count as usize);
            modes.truncate(mode_count as usize);
            return Ok((paths, modes));
        }
        Err(ERROR_INSUFFICIENT_BUFFER.0 as i32)
    }

    /// Detaches a non-primary virtual display cleanly via Windows CCD (`SetDisplayConfig`) by
    /// omitting ONLY its active path without writing a `0x0` GDI registry mode or overwriting
    /// Windows' saved extended DisplayConfig topology database.
    pub fn detach_virtual_display_ccd_win32(device_name: &str) -> Result<bool, i32> {
        let needle = device_name.trim();
        if needle.is_empty() {
            return Ok(false);
        }
        let (paths, modes) = query_display_config_win32(QDC_ONLY_ACTIVE_PATHS)?;
        if paths.len() < 2 {
            return Ok(false);
        }

        let mut target_idx: Option<usize> = None;
        for (idx, p) in paths.iter().enumerate() {
            let mut src_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: p.sourceInfo.adapterId,
                    id: p.sourceInfo.id,
                },
                ..Default::default()
            };
            let rc = unsafe {
                DisplayConfigGetDeviceInfo(
                    (&raw mut src_name).cast::<DISPLAYCONFIG_DEVICE_INFO_HEADER>(),
                )
            };
            if rc == ERROR_SUCCESS.0 as i32 {
                let gdi = utf16_z_to_string(&src_name.viewGdiDeviceName);
                if gdi.eq_ignore_ascii_case(needle) {
                    target_idx = Some(idx);
                    break;
                }
            }
        }
        let Some(remove_idx) = target_idx else {
            return Ok(false);
        };

        let remaining: Vec<DISPLAYCONFIG_PATH_INFO> = paths
            .iter()
            .enumerate()
            .filter(|&(idx, _)| idx != remove_idx)
            .map(|(_, p)| *p)
            .collect();
        if remaining.is_empty() {
            return Ok(false);
        }

        let rc = unsafe {
            SetDisplayConfig(
                Some(&remaining),
                Some(&modes),
                SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
            )
        };
        if rc == ERROR_SUCCESS.0 as i32 {
            return Ok(true);
        }

        let remaining_auto: Vec<DISPLAYCONFIG_PATH_INFO> = remaining
            .iter()
            .map(|p| {
                let mut out = *p;
                out.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
                out.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
                out
            })
            .collect();
        let rc2 = unsafe {
            SetDisplayConfig(
                Some(&remaining_auto),
                None,
                SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
            )
        };
        if rc2 == ERROR_SUCCESS.0 as i32 {
            Ok(true)
        } else {
            Err(rc2)
        }
    }

    /// Re-attaches an inactive IddCx virtual display path using Windows CCD (`QueryDisplayConfig`
    /// + `SetDisplayConfig`).
    ///
    /// Iterates ALL ranked inactive virtual paths (trying MSDN auto-mode negotiation with
    /// `modeInfoArray = None` and `DISPLAYCONFIG_PATH_MODE_IDX_INVALID` on every path first, then
    /// preserved modes), and falls back cleanly to valid `SDC_TOPOLOGY_EXTEND | SDC_APPLY` (never
    /// combining illegal `SDC_SAVE_TO_DATABASE` / `SDC_ALLOW_CHANGES` with `SDC_TOPOLOGY_EXTEND`).
    pub fn reattach_virtual_display_ccd_win32(preferred_device: Option<&str>) -> Result<bool, i32> {
        let pref = preferred_device.map(str::trim).filter(|s| !s.is_empty());
        let (paths, modes) = query_display_config_win32(QDC_ALL_PATHS)?;
        if paths.is_empty() {
            return Ok(false);
        }

        let mut active_sources = std::collections::HashSet::<(i32, u32, u32)>::new();
        let mut active_targets = std::collections::HashSet::<(i32, u32, u32)>::new();
        for p in &paths {
            if (p.flags & DISPLAYCONFIG_PATH_ACTIVE) != 0 {
                active_sources.insert((
                    p.sourceInfo.adapterId.HighPart,
                    p.sourceInfo.adapterId.LowPart,
                    p.sourceInfo.id,
                ));
                active_targets.insert((
                    p.targetInfo.adapterId.HighPart,
                    p.targetInfo.adapterId.LowPart,
                    p.targetInfo.id,
                ));
            }
        }

        let mut candidates = Vec::new();
        for (idx, p) in paths.iter().enumerate() {
            if (p.flags & DISPLAYCONFIG_PATH_ACTIVE) != 0 || !p.targetInfo.targetAvailable.as_bool()
            {
                continue;
            }
            let src_key = (
                p.sourceInfo.adapterId.HighPart,
                p.sourceInfo.adapterId.LowPart,
                p.sourceInfo.id,
            );
            let tgt_key = (
                p.targetInfo.adapterId.HighPart,
                p.targetInfo.adapterId.LowPart,
                p.targetInfo.id,
            );
            if active_sources.contains(&src_key) || active_targets.contains(&tgt_key) {
                continue;
            }

            let mut score: u8 = 0;
            if p.targetInfo.outputTechnology == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL {
                score = score.max(2);
            }

            let mut src_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: p.sourceInfo.adapterId,
                    id: p.sourceInfo.id,
                },
                ..Default::default()
            };
            if unsafe {
                DisplayConfigGetDeviceInfo(
                    (&raw mut src_name).cast::<DISPLAYCONFIG_DEVICE_INFO_HEADER>(),
                )
            } == ERROR_SUCCESS.0 as i32
            {
                let gdi = utf16_z_to_string(&src_name.viewGdiDeviceName);
                if let Some(pref_dev) = pref
                    && gdi.eq_ignore_ascii_case(pref_dev)
                {
                    score = score.max(10);
                }
            }

            let mut tgt_name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                    adapterId: p.targetInfo.adapterId,
                    id: p.targetInfo.id,
                },
                ..Default::default()
            };
            if unsafe {
                DisplayConfigGetDeviceInfo(
                    (&raw mut tgt_name).cast::<DISPLAYCONFIG_DEVICE_INFO_HEADER>(),
                )
            } == ERROR_SUCCESS.0 as i32
            {
                let friendly = utf16_z_to_string(&tgt_name.monitorFriendlyDeviceName);
                let path_str = utf16_z_to_string(&tgt_name.monitorDevicePath);
                let kind = detect_driver_kind(&friendly, &path_str);
                if kind.is_available() || is_virtual_display_adapter(&friendly, &path_str) {
                    score = score.max(4 + kind.priority());
                }
            }

            let mut adapter_name = DISPLAYCONFIG_ADAPTER_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_ADAPTER_NAME>() as u32,
                    adapterId: p.sourceInfo.adapterId,
                    id: 0,
                },
                ..Default::default()
            };
            if unsafe {
                DisplayConfigGetDeviceInfo(
                    (&raw mut adapter_name).cast::<DISPLAYCONFIG_DEVICE_INFO_HEADER>(),
                )
            } == ERROR_SUCCESS.0 as i32
            {
                let adapter_path = utf16_z_to_string(&adapter_name.adapterDevicePath);
                let kind = detect_driver_kind(&adapter_path, &adapter_path);
                if kind.is_available() || is_virtual_display_adapter(&adapter_path, &adapter_path) {
                    score = score.max(3 + kind.priority());
                }
            }

            if score > 0 {
                candidates.push(CcdVirtualPathCandidate {
                    path_index: idx,
                    score,
                    adapter_key: (
                        p.targetInfo.adapterId.HighPart,
                        p.targetInfo.adapterId.LowPart,
                    ),
                    target_id: p.targetInfo.id,
                });
            }
        }

        let ranked = rank_ccd_virtual_path_candidates(candidates);
        for cand in ranked {
            let target_idx = cand.path_index;

            // Attempt 1 (official MSDN mode-auto pattern): pass `modeInfoArray = None` with every
            // path's `modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID` so Windows CCD cleanly
            // synthesizes valid source & target modes for the newly activated IddCx output.
            let next_paths_auto: Vec<DISPLAYCONFIG_PATH_INFO> = paths
                .iter()
                .enumerate()
                .filter(|&(idx, p)| (p.flags & DISPLAYCONFIG_PATH_ACTIVE) != 0 || idx == target_idx)
                .map(|(idx, p)| {
                    let mut out = *p;
                    if idx == target_idx {
                        out.flags |= DISPLAYCONFIG_PATH_ACTIVE;
                    }
                    out.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
                    out.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
                    out
                })
                .collect();

            let rc_auto = unsafe {
                SetDisplayConfig(
                    Some(&next_paths_auto),
                    None,
                    SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
                )
            };
            if rc_auto == ERROR_SUCCESS.0 as i32 {
                info!(
                    "CCD SetDisplayConfig(auto-modes) activated virtual display path idx={target_idx} (score={}, paths={})",
                    cand.score,
                    next_paths_auto.len()
                );
                return Ok(true);
            }

            // Attempt 2: preserve existing active paths' mode entries and let CCD resolve only the
            // newly activated virtual path.
            let next_paths_modes: Vec<DISPLAYCONFIG_PATH_INFO> = paths
                .iter()
                .enumerate()
                .filter(|&(idx, p)| (p.flags & DISPLAYCONFIG_PATH_ACTIVE) != 0 || idx == target_idx)
                .map(|(idx, p)| {
                    let mut out = *p;
                    if idx == target_idx {
                        out.flags |= DISPLAYCONFIG_PATH_ACTIVE;
                        out.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
                        out.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
                    }
                    out
                })
                .collect();

            let rc_modes = unsafe {
                SetDisplayConfig(
                    Some(&next_paths_modes),
                    Some(&modes),
                    SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
                )
            };
            if rc_modes == ERROR_SUCCESS.0 as i32 {
                info!(
                    "CCD SetDisplayConfig(with-modes) activated virtual display path idx={target_idx} (score={}, paths={})",
                    cand.score,
                    next_paths_modes.len()
                );
                return Ok(true);
            }

            warn!(
                "Targeted CCD SetDisplayConfig failed for path idx={target_idx} (score={}, auto_rc={rc_auto}, modes_rc={rc_modes})",
                cand.score
            );
        }

        // Final documented CCD fallback: valid Win+P Extend (`SDC_TOPOLOGY_EXTEND | SDC_APPLY`
        // strictly without disallowed `SDC_SAVE_TO_DATABASE` / `SDC_ALLOW_CHANGES`).
        let ext_rc = unsafe { SetDisplayConfig(None, None, SDC_TOPOLOGY_EXTEND | SDC_APPLY) };
        if ext_rc == ERROR_SUCCESS.0 as i32 {
            info!("CCD SetDisplayConfig(SDC_TOPOLOGY_EXTEND | SDC_APPLY) succeeded");
            Ok(true)
        } else {
            Err(ext_rc)
        }
    }

    /// Restores a previously snapshotted `DEVMODEW` atomically, skipping no-op resets and trying
    /// dynamic `CDS_TYPE(0)` before registry-backed commit to minimize DWM/DXGI disruption.
    pub fn restore_devmode_win32(device_name: &str, saved: &DEVMODEW) -> Result<(), i32> {
        let dev_w = to_wide_null(device_name);
        let saved_pos = unsafe { saved.Anonymous1.Anonymous2.dmPosition };
        let saved_orient = unsafe { saved.Anonymous1.Anonymous2.dmDisplayOrientation.0 };

        let mut cur_dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if unsafe {
            EnumDisplaySettingsExW(
                PCWSTR::from_raw(dev_w.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut cur_dm,
                ENUM_DISPLAY_SETTINGS_FLAGS(0),
            )
            .as_bool()
        } {
            let cur_pos = unsafe { cur_dm.Anonymous1.Anonymous2.dmPosition };
            let cur_orient = unsafe { cur_dm.Anonymous1.Anonymous2.dmDisplayOrientation.0 };
            if let (Ok(sw), Ok(sh), Ok(shz)) = (
                u16::try_from(saved.dmPelsWidth),
                u16::try_from(saved.dmPelsHeight),
                u16::try_from(saved.dmDisplayFrequency),
            ) && devmode_already_matches(
                cur_dm.dmPelsWidth,
                cur_dm.dmPelsHeight,
                cur_dm.dmDisplayFrequency,
                cur_pos.x,
                cur_pos.y,
                cur_orient,
                sw,
                sh,
                shz,
                saved_pos.x,
                saved_pos.y,
                saved_orient,
            ) {
                return Ok(());
            }
        }

        let mut dm = *saved;
        dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        dm.dmFields = DM_PELSWIDTH
            | DM_PELSHEIGHT
            | DM_DISPLAYFREQUENCY
            | DM_POSITION
            | DM_DISPLAYORIENTATION;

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
        let (paths, _modes) = query_display_config_win32(QDC_ONLY_ACTIVE_PATHS).ok()?;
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
            detect_driver_kind("OrayIddDriver Device", r"ROOT\DISPLAY\0000"),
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
            g.snapshots.insert(
                normalize_device_key(&base_snap.device_name),
                base_snap.clone(),
            );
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

    #[test]
    fn multi_device_snapshots_preserve_pending_display_a_and_migrate_legacy_single_json() {
        let dir = std::env::temp_dir().join(format!("vela-vdd-multi-dev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("vdd-recovery-snapshot.json");

        // 1. Start from a legacy single-snapshot JSON for Display A (`\\.\DISPLAY1`).
        let legacy_a = r#"{
            "device_name": "\\\\.\\DISPLAY1",
            "width": 3840,
            "height": 2160,
            "refresh_hz": 60,
            "pos_x": 0,
            "pos_y": 0,
            "orientation_raw": 0,
            "dpi_scale_rel": -1
        }"#;
        std::fs::write(&path, legacy_a).unwrap();
        assert!(has_pending_recovery_snapshots_at(&path));

        // 2. Mutating Display B (`\\.\DISPLAY2`) MUST migrate the file to v2 per-device JSON
        //    WITHOUT overwriting Display A's pending baseline!
        let snap_b = DisplaySnapshot {
            device_name: r"\\.\DISPLAY2".to_string(),
            width: 2560,
            height: 1600,
            refresh_hz: 120,
            pos_x: 3840,
            pos_y: 0,
            orientation_raw: DMDO_DEFAULT_RAW,
            dpi_scale_rel: Some(0),
            pending_mode_restore: true,
            pending_dpi_restore: true,
        };
        save_recovery_snapshot_to(&path, &snap_b).unwrap();

        let all = load_recovery_snapshots_from(&path);
        assert_eq!(
            all.len(),
            2,
            "both Display A and Display B must be retained"
        );
        let a_loaded = all.get(r"\\.\DISPLAY1").expect("Display A migrated intact");
        assert_eq!((a_loaded.width, a_loaded.height), (3840, 2160));
        assert!(a_loaded.pending_mode_restore);
        assert!(a_loaded.pending_dpi_restore);
        assert_eq!(all.get(r"\\.\DISPLAY2"), Some(&snap_b));

        // Verify persisted JSON uses the versioned multi-device envelope.
        let raw_v2 = std::fs::read_to_string(&path).unwrap();
        let store: RecoverySnapshotStore = serde_json::from_str(&raw_v2).unwrap();
        assert_eq!(store.version, RECOVERY_SNAPSHOT_STORE_VERSION);
        assert_eq!(store.devices.len(), 2);

        // 3. Restoring Display B completely MUST remove ONLY Display B and leave Display A intact!
        let b_attempt = execute_snapshot_restore_at(&path, &snap_b, |_| Ok(()), |_, _| true);
        assert_eq!(b_attempt.status, SnapshotRestoreStatus::Complete);
        assert!(b_attempt.remaining.is_none());
        let after_b = load_recovery_snapshots_from(&path);
        assert_eq!(after_b.len(), 1);
        assert!(after_b.contains_key(r"\\.\DISPLAY1"));
        assert!(!after_b.contains_key(r"\\.\DISPLAY2"));
        assert!(has_pending_recovery_snapshots_at(&path));

        // 4. Re-add Display B and test WM_DISPLAYCHANGE-style recovery while Display B is active:
        //    Display B is excluded (live session), Display A recovers cleanly & is removed!
        save_recovery_snapshot_to(&path, &snap_b).unwrap();
        let mut restored_devs = Vec::new();
        let excl_status = recover_orphaned_snapshots_at_with_ops_excluding(
            &path,
            Some(r"\\.\display2"), // case-insensitive match!
            |s| {
                restored_devs.push(s.device_name.clone());
                Ok(())
            },
            |_, _| true,
        );
        assert_eq!(excl_status, Some(SnapshotRestoreStatus::Complete));
        assert_eq!(restored_devs, vec![r"\\.\DISPLAY1".to_string()]);
        let after_excl = load_recovery_snapshots_from(&path);
        assert_eq!(after_excl.len(), 1);
        assert!(
            after_excl.contains_key(r"\\.\DISPLAY2"),
            "active Display B snapshot must remain protected during excluded recovery"
        );

        // 5. Partial multi-device recovery: add detached Display C (`\\.\DISPLAY9`) alongside
        //    Display B; Display B recovers while Display C fails -> Partial, only Display C remains.
        let snap_c = DisplaySnapshot {
            device_name: r"\\.\DISPLAY9".to_string(),
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            pos_x: -1920,
            pos_y: 0,
            orientation_raw: DMDO_DEFAULT_RAW,
            dpi_scale_rel: None,
            pending_mode_restore: true,
            pending_dpi_restore: false,
        };
        save_recovery_snapshot_to(&path, &snap_c).unwrap();
        let partial = recover_orphaned_snapshot_at_with_ops(
            &path,
            |s| {
                if s.device_name.eq_ignore_ascii_case(r"\\.\DISPLAY2") {
                    Ok(())
                } else {
                    Err(-2)
                }
            },
            |_, _| true,
        );
        assert_eq!(
            partial,
            Some(SnapshotRestoreStatus::Partial {
                mode_restored: true,
                dpi_restored: true,
            })
        );
        let after_partial = load_recovery_snapshots_from(&path);
        assert_eq!(after_partial.len(), 1);
        assert!(after_partial.contains_key(r"\\.\DISPLAY9"));

        // 6. Final recovery succeeds for Display C -> Complete and file is removed!
        let final_res = recover_orphaned_snapshot_at_with_ops(&path, |_| Ok(()), |_, _| true);
        assert_eq!(final_res, Some(SnapshotRestoreStatus::Complete));
        assert!(!has_pending_recovery_snapshots_at(&path));
        assert!(
            !path.exists(),
            "snapshot file must be deleted when all devices finish"
        );

        // 7. VirtualDisplayManager in-memory multi-device retention: Display B restores while
        //    Display A fails -> Display A stays retained in manager & on disk for next retry.
        let snap_a = DisplaySnapshot {
            device_name: r"\\.\DISPLAY1".to_string(),
            width: 3840,
            height: 2160,
            refresh_hz: 60,
            pos_x: 0,
            pos_y: 0,
            orientation_raw: DMDO_DEFAULT_RAW,
            dpi_scale_rel: Some(-1),
            pending_mode_restore: true,
            pending_dpi_restore: true,
        };
        save_recovery_snapshot_to(&path, &snap_a).unwrap();
        save_recovery_snapshot_to(&path, &snap_b).unwrap();
        let mgr = VirtualDisplayManager::new();
        {
            let mut g = mgr.state.lock().unwrap();
            g.snapshots
                .insert(normalize_device_key(&snap_a.device_name), snap_a.clone());
            g.snapshots
                .insert(normalize_device_key(&snap_b.device_name), snap_b.clone());
            g.simulated_only = false;
        }
        let mgr_partial = mgr.restore_and_release_with_ops(
            &path,
            |s| {
                if s.device_name.eq_ignore_ascii_case(r"\\.\DISPLAY2") {
                    Ok(())
                } else {
                    Err(-2)
                }
            },
            |s, _| s.device_name.eq_ignore_ascii_case(r"\\.\DISPLAY2"),
        );
        assert_eq!(
            mgr_partial,
            Some(SnapshotRestoreStatus::Partial {
                mode_restored: true,
                dpi_restored: true,
            })
        );
        assert_eq!(mgr.pending_snapshots(), vec![snap_a.clone()]);
        assert_eq!(
            load_recovery_snapshots_from(&path),
            BTreeMap::from([(normalize_device_key(&snap_a.device_name), snap_a)])
        );
        let mgr_final = mgr.restore_and_release_with_ops(&path, |_| Ok(()), |_, _| true);
        assert_eq!(mgr_final, Some(SnapshotRestoreStatus::Complete));
        assert!(mgr.pending_snapshots().is_empty());
        assert!(!path.exists());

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

    #[test]
    fn can_safely_detach_virtual_display_enforces_all_safety_invariants() {
        let phys = physical_monitor();
        let virt = virtual_monitor();

        // 1. Allows non-primary virtual display when >= 2 active monitors exist (case-insensitive).
        assert!(can_safely_detach_virtual_display(
            r"\\.\DISPLAY2",
            &[phys.clone(), virt.clone()]
        ));
        assert!(can_safely_detach_virtual_display(
            r"\\.\display2",
            &[phys.clone(), virt.clone()]
        ));

        // 2. Rejects physical display (even when non-primary and >= 2 monitors exist).
        let secondary_phys = MonitorDescriptor {
            device_name: r"\\.\DISPLAY3".to_string(),
            adapter_string: "Dell U2723QE".to_string(),
            is_primary: false,
            is_virtual: false,
            ..phys.clone()
        };
        assert!(!can_safely_detach_virtual_display(
            r"\\.\DISPLAY1",
            &[phys.clone(), virt.clone()]
        ));
        assert!(!can_safely_detach_virtual_display(
            r"\\.\DISPLAY3",
            &[phys.clone(), secondary_phys]
        ));

        // 3. Rejects primary display even if it is virtual!
        let primary_virt = MonitorDescriptor {
            is_primary: true,
            ..virt.clone()
        };
        let non_primary_phys = MonitorDescriptor {
            is_primary: false,
            ..phys.clone()
        };
        assert!(!can_safely_detach_virtual_display(
            r"\\.\DISPLAY2",
            &[non_primary_phys, primary_virt]
        ));

        // 4. Rejects sole monitor (active_monitors.len() < 2), even if virtual & non-primary.
        assert!(!can_safely_detach_virtual_display(
            r"\\.\DISPLAY2",
            std::slice::from_ref(&virt)
        ));
        assert!(!can_safely_detach_virtual_display(r"\\.\DISPLAY2", &[]));

        // 5. Rejects empty or unknown device name.
        assert!(!can_safely_detach_virtual_display(
            "",
            &[phys.clone(), virt.clone()]
        ));
        assert!(!can_safely_detach_virtual_display(
            r"\\.\DISPLAY99",
            &[phys, virt]
        ));
    }

    #[test]
    fn disp_change_code_names_cover_common_win32_codes() {
        assert_eq!(disp_change_code_name(0), "DISP_CHANGE_SUCCESSFUL");
        assert_eq!(disp_change_code_name(1), "DISP_CHANGE_RESTART");
        assert_eq!(disp_change_code_name(-1), "DISP_CHANGE_FAILED");
        assert_eq!(disp_change_code_name(-2), "DISP_CHANGE_BADMODE");
        assert_eq!(disp_change_code_name(-4), "DISP_CHANGE_BADFLAGS");
        assert_eq!(disp_change_code_name(-5), "DISP_CHANGE_BADPARAM");
        assert_eq!(disp_change_code_name(-99), "DISP_CHANGE_UNKNOWN");
    }

    #[test]
    fn choose_safe_reattach_dimensions_prefers_unrotated_landscape_1080p() {
        let modes = vec![
            DisplayModeCandidate {
                width: 1848,
                height: 2960,
                refresh_hz: 120,
                orientation_raw: DMDO_90_RAW,
            },
            DisplayModeCandidate {
                width: 2560,
                height: 1600,
                refresh_hz: 120,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
            DisplayModeCandidate {
                width: 1920,
                height: 1080,
                refresh_hz: 60,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
        ];
        assert_eq!(choose_safe_reattach_dimensions(&modes), (1920, 1080, 60));
        assert_eq!(choose_safe_reattach_dimensions(&[]), (1920, 1080, 60));
    }

    #[test]
    fn poll_helpers_wait_for_delayed_virtual_monitor_and_mode_settle() {
        let phys = physical_monitor();
        let virt = virtual_monitor();

        let mut tries = 0usize;
        let ready = poll_until_virtual_monitor_ready(
            std::time::Duration::from_millis(250),
            std::time::Duration::from_millis(10),
            || {
                tries += 1;
                if tries < 3 {
                    vec![phys.clone()]
                } else {
                    vec![phys.clone(), virt.clone()]
                }
            },
        );
        assert_eq!(tries, 3);
        assert_eq!(ready.unwrap().device_name, r"\\.\DISPLAY2");

        let mut mode_tries = 0usize;
        let settled = poll_until_monitor_matches_mode(
            r"\\.\DISPLAY2",
            1848,
            2960,
            std::time::Duration::from_millis(250),
            std::time::Duration::from_millis(10),
            || {
                mode_tries += 1;
                let mut v = virt.clone();
                if mode_tries >= 2 {
                    v.width = 1848;
                    v.height = 2960;
                }
                vec![phys.clone(), v]
            },
        )
        .unwrap();
        assert_eq!(mode_tries, 2);
        assert_eq!((settled.width, settled.height), (1848, 2960));
    }

    #[test]
    fn mid_session_restore_without_detach_preserves_detach_candidate_for_disconnect() {
        let phys = physical_monitor();
        let virt = virtual_monitor();
        let mgr = VirtualDisplayManager::new();
        let spec = VirtualDisplaySpec {
            width: 2560,
            height: 1600,
            refresh_hz: 120,
            scale: 2,
            orientation: Orientation::Landscape,
            placement: DisplayPlacement::Corner,
        };
        let res = mgr.ensure_display_simulated(spec, &[phys, virt], &[]);
        assert!(res.is_virtual());

        // Mid-session switch to physical monitor: allow_detach = false clears active_device
        // but retains `detach_candidate_device` so final disconnect still auto-detaches VDD.
        assert!(mgr.restore_and_release_with_detach(false));
        assert!(mgr.active_device_name().is_none());
        assert_eq!(
            mgr.state.lock().unwrap().detach_candidate_device.as_deref(),
            Some(r"\\.\DISPLAY2")
        );

        // Final session disconnect: allow_detach = true consumes `detach_candidate_device`.
        let _ = mgr.restore_and_release_with_detach(true);
        assert!(mgr.state.lock().unwrap().detach_candidate_device.is_none());
    }

    #[test]
    fn physical_desktop_bounds_unions_dual_and_left_of_primary_monitors_and_avoids_overlap() {
        let primary_2k = MonitorDescriptor {
            device_name: r"\\.\DISPLAY1".to_string(),
            adapter_string: "NVIDIA GeForce RTX 4080".to_string(),
            is_primary: true,
            is_virtual: false,
            left: 0,
            top: 0,
            width: 2560,
            height: 1440,
            scale: 1,
            refresh_hz: 144,
        };
        let secondary_right = MonitorDescriptor {
            device_name: r"\\.\DISPLAY2".to_string(),
            adapter_string: "NVIDIA GeForce RTX 4080".to_string(),
            is_primary: false,
            is_virtual: false,
            left: 2560,
            top: 0,
            width: 2560,
            height: 1440,
            scale: 1,
            refresh_hz: 144,
        };
        let vdd = MonitorDescriptor {
            device_name: r"\\.\DISPLAY50".to_string(),
            adapter_string: "Virtual Display Driver".to_string(),
            is_primary: false,
            is_virtual: true,
            left: 5120,
            top: 0,
            width: 2960,
            height: 1664,
            scale: 2,
            refresh_hz: 120,
        };

        // 1. Dual side-by-side physical monitors (DISPLAY1 + DISPLAY2) plus active VDD:
        //    union bounds must span [0..5120, 0..1440] and ignore the virtual monitor itself.
        let dual_right = vec![primary_2k.clone(), secondary_right.clone(), vdd.clone()];
        let bounds_dual = compute_physical_desktop_bounds(&dual_right).expect("dual union bounds");
        assert_eq!(bounds_dual, (0, 0, 5120, 1440));
        assert_eq!(
            compute_virtual_placement_origin(bounds_dual, 1664, 2960, DisplayPlacement::Right),
            (5120, 0)
        );
        assert_eq!(
            compute_virtual_placement_origin(bounds_dual, 1664, 2960, DisplayPlacement::Left),
            (-1664, 0)
        );
        assert_eq!(
            compute_virtual_placement_origin(bounds_dual, 1664, 2960, DisplayPlacement::Corner),
            (5120, 1440)
        );

        // 2. Left-of-primary secondary physical monitor (-1920, 0, 1920x1080) + primary (0, 0, 2560x1440):
        //    union bounds must span [-1920..2560, 0..1440] (width = 4480, height = 1440).
        let secondary_left = MonitorDescriptor {
            device_name: r"\\.\DISPLAY2".to_string(),
            adapter_string: "NVIDIA GeForce RTX 4080".to_string(),
            is_primary: false,
            is_virtual: false,
            left: -1920,
            top: 0,
            width: 1920,
            height: 1080,
            scale: 1,
            refresh_hz: 60,
        };
        let dual_left = vec![secondary_left, primary_2k.clone()];
        let bounds_left = compute_physical_desktop_bounds(&dual_left).expect("left union bounds");
        assert_eq!(bounds_left, (-1920, 0, 4480, 1440));
        assert_eq!(
            compute_virtual_placement_origin(bounds_left, 1664, 2960, DisplayPlacement::Left),
            (-1920 - 1664, 0)
        );
        assert_eq!(
            compute_virtual_placement_origin(bounds_left, 1664, 2960, DisplayPlacement::Right),
            (2560, 0)
        );

        // 3. Fallback when all monitors are virtual: falls back to primary virtual monitor bounds;
        //    empty slice returns None.
        let primary_vdd = MonitorDescriptor {
            is_primary: true,
            left: 100,
            top: 50,
            width: 1920,
            height: 1080,
            ..vdd.clone()
        };
        assert_eq!(
            compute_physical_desktop_bounds(std::slice::from_ref(&primary_vdd)),
            Some((100, 50, 1920, 1080))
        );
        assert_eq!(compute_physical_desktop_bounds(&[]), None);

        // 4. End-to-end simulated dual-monitor ensure_display_simulated: rotating VDD to portrait
        //    with DisplayPlacement::Right MUST place VDD at (5120, 0), never overlapping DISPLAY2!
        let mgr = VirtualDisplayManager::new();
        let portrait_spec = VirtualDisplaySpec {
            width: 1664,
            height: 2960,
            refresh_hz: 120,
            scale: 2,
            orientation: Orientation::Portrait,
            placement: DisplayPlacement::Right,
        };
        let res = mgr.ensure_display_simulated(portrait_spec, &dual_right, &[]);
        match res {
            VirtualDisplayResult::VirtualActive(active) => {
                assert_eq!((active.monitor.left, active.monitor.top), (5120, 0));
                assert_eq!((active.monitor.width, active.monitor.height), (1664, 2960));
                let disp2_right = secondary_right.left + i32::from(secondary_right.width);
                assert!(
                    active.monitor.left >= disp2_right,
                    "VDD left ({}) must not overlap DISPLAY2 right edge ({})",
                    active.monitor.left,
                    disp2_right
                );
            }
            other => panic!("expected VirtualActive, got {other:?}"),
        }
    }

    #[test]
    fn prunes_vanished_ghost_display_snapshots_while_preserving_detached_and_excluded_devices() {
        let dir = std::env::temp_dir().join(format!(
            "vela-vdd-prune-ghosts-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("vdd-recovery-snapshot.json");

        let make_snap = |dev: &str| DisplaySnapshot {
            device_name: dev.to_string(),
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            pos_x: 5120,
            pos_y: 0,
            orientation_raw: DMDO_DEFAULT_RAW,
            dpi_scale_rel: Some(0),
            pending_mode_restore: true,
            pending_dpi_restore: true,
        };

        // 1. Store vanished ghost DISPLAY15, existing-but-detached DISPLAY47, and excluded active DISPLAY50.
        let ghost_15 = make_snap(r"\\.\DISPLAY15");
        let detached_47 = make_snap(r"\\.\DISPLAY47");
        let active_50 = make_snap(r"\\.\DISPLAY50");
        save_recovery_snapshot_to(&path, &ghost_15).unwrap();
        save_recovery_snapshot_to(&path, &detached_47).unwrap();
        save_recovery_snapshot_to(&path, &active_50).unwrap();

        // Recovery fails for both non-excluded devices; adapter table still contains DISPLAY47 (detached),
        // does NOT contain ghost DISPLAY15, and DISPLAY50 is excluded (must NEVER be pruned!).
        let status = recover_orphaned_snapshots_at_with_ops_and_prune_excluding(
            &path,
            Some(r"\\.\display50"),
            |_| Err(-1),
            |_, _| false,
            |dev| dev.eq_ignore_ascii_case(r"\\.\DISPLAY47"),
        );
        assert_eq!(
            status,
            Some(SnapshotRestoreStatus::Failed),
            "existing detached DISPLAY47 remains pending so overall status stays Failed"
        );
        let remaining = load_recovery_snapshots_from(&path);
        assert!(
            !remaining.contains_key(r"\\.\DISPLAY15"),
            "vanished ghost DISPLAY15 must be pruned on failed recovery"
        );
        assert_eq!(
            remaining.get(r"\\.\DISPLAY47"),
            Some(&detached_47),
            "existing-but-detached DISPLAY47 must retain its snapshot on failure"
        );
        assert_eq!(
            remaining.get(r"\\.\DISPLAY50"),
            Some(&active_50),
            "excluded active DISPLAY50 must NEVER be pruned"
        );

        // 2. Direct prune helper preserves detached existing device & excluded device, prunes vanished ghost.
        let ghost_26 = make_snap(r"\\.\DISPLAY26");
        save_recovery_snapshot_to(&path, &ghost_26).unwrap();
        let pruned = prune_missing_device_snapshots_at(&path, Some(r"\\.\DISPLAY50"), |dev| {
            dev.eq_ignore_ascii_case(r"\\.\DISPLAY47")
        });
        assert_eq!(pruned, vec![r"\\.\DISPLAY26".to_string()]);
        let after_direct = load_recovery_snapshots_from(&path);
        assert_eq!(after_direct.len(), 2);
        assert!(after_direct.contains_key(r"\\.\DISPLAY47"));
        assert!(after_direct.contains_key(r"\\.\DISPLAY50"));

        // 3. When ONLY vanished ghosts remain (no existing detached devices), recovery prunes them
        //    cleanly, deletes the snapshot file, and returns Complete.
        clear_recovery_snapshot_at(&path);
        save_recovery_snapshot_to(&path, &ghost_15).unwrap();
        save_recovery_snapshot_to(&path, &ghost_26).unwrap();
        let all_ghosts_status = recover_orphaned_snapshots_at_with_ops_and_prune_excluding(
            &path,
            None,
            |_| Err(-1),
            |_, _| false,
            |_| false,
        );
        assert_eq!(all_ghosts_status, Some(SnapshotRestoreStatus::Complete));
        assert!(
            !path.exists(),
            "recovery snapshot file must be removed once all vanished ghosts are pruned"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disconnect_reclaim_sets_cooldown_and_reconciles_immediate_reconnect_with_renumbered_vdd() {
        let phys = physical_monitor();
        let virt_old = virtual_monitor();
        let virt_renumbered = MonitorDescriptor {
            device_name: r"\\.\DISPLAY3".to_string(),
            adapter_string: "Parsec Virtual Display Adapter".to_string(),
            ..virt_old.clone()
        };

        // 1. Detach end-state polling confirms DISPLAY2 leaves live enumeration on poll #3.
        let mut detach_polls = 0usize;
        let detached = poll_until_virtual_monitor_detached(
            r"\\.\DISPLAY2",
            std::time::Duration::from_millis(250),
            std::time::Duration::from_millis(5),
            || {
                detach_polls += 1;
                if detach_polls < 3 {
                    vec![phys.clone(), virt_old.clone()]
                } else {
                    vec![phys.clone()]
                }
            },
        );
        assert!(detached);
        assert_eq!(detach_polls, 3);

        // 2. Post-detach settle cooldown returns exact remaining wait and None once elapsed.
        let now = std::time::Instant::now();
        let detach_ts = now - std::time::Duration::from_millis(120);
        let rem = post_detach_remaining_cooldown(
            Some(detach_ts),
            now,
            std::time::Duration::from_millis(350),
        );
        assert_eq!(rem, Some(std::time::Duration::from_millis(230)));
        assert_eq!(
            post_detach_remaining_cooldown(
                Some(now - std::time::Duration::from_millis(500)),
                now,
                std::time::Duration::from_millis(350),
            ),
            None
        );

        // 3. Reconnect reconciler honors post-detach settle wait, survives transient attempt #1
        //    failure while PnP/CCD settles, rejects unready HMONITOR, and succeeds cleanly once
        //    renumbered DISPLAY3 reports live capture readiness — zero manual VDD restart!
        let mut sleeps = Vec::new();
        let mut reattach_attempts = Vec::new();
        let mut ready_checks = 0usize;
        let reconciled = reconcile_virtual_display_attach(
            REATTACH_MAX_ATTEMPTS,
            Some(std::time::Duration::from_millis(230)),
            || vec![phys.clone()],
            |dev| {
                ready_checks += 1;
                // First readiness check for DISPLAY3 simulates HMONITOR not yet bound; second passes.
                dev.eq_ignore_ascii_case(r"\\.\DISPLAY3") && ready_checks >= 2
            },
            |attempt| {
                reattach_attempts.push(attempt);
                match attempt {
                    1 => None,                          // Transient CCD/PnP lag immediately after detach
                    2 => Some(virt_renumbered.clone()), // Not capture-ready yet on check #1
                    3 => Some(virt_renumbered.clone()), // Capture-ready on check #2
                    _ => None,
                }
            },
            |d| sleeps.push(d),
        );
        assert_eq!(reattach_attempts, vec![1, 2, 3]);
        assert_eq!(
            sleeps,
            vec![
                std::time::Duration::from_millis(230),
                std::time::Duration::from_millis(150),
                std::time::Duration::from_millis(300),
            ]
        );
        assert_eq!(
            reconciled.expect("reconciled DISPLAY3").device_name,
            r"\\.\DISPLAY3"
        );

        // 4. End-state truth: when live monitor NEVER becomes capture-ready, reconciler MUST
        //    return None instead of fabricating a phantom VirtualActive!
        let unready_res = reconcile_virtual_display_attach(
            2,
            None,
            || vec![phys.clone(), virt_old.clone()],
            |_| false,
            |_| Some(virt_old.clone()),
            |_| {},
        );
        assert!(
            unready_res.is_none(),
            "reconciler must never accept a virtual display that is not capture-ready"
        );
    }

    #[test]
    fn wm_displaychange_recovery_skips_while_vdd_op_lock_is_held_and_never_clobbers_active_display()
    {
        use std::sync::{Arc, mpsc};

        let mgr = Arc::new(VirtualDisplayManager::new());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let mgr_bg = Arc::clone(&mgr);
        let worker = std::thread::spawn(move || {
            let _op = mgr_bg.op_lock.lock().unwrap();
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
        });

        entered_rx.recv().unwrap();

        // Simulate WM_DISPLAYCHANGE arriving synchronously/asynchronously on the GUI thread while
        // `ensure_display` holds `op_lock` (before `active_device` has been committed): MUST return
        // `None` immediately without blocking or reverting the in-flight virtual display!
        let t0 = std::time::Instant::now();
        let status = mgr.retry_pending_recovery_on_display_change();
        assert!(status.is_none());
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(100),
            "retry_pending_recovery_on_display_change must never block WM_DISPLAYCHANGE while op_lock is held"
        );

        let _ = release_tx.send(());
        worker.join().unwrap();
    }

    #[test]
    fn ccd_virtual_path_ranking_prioritizes_preferred_and_deduplicates_targets() {
        let candidates = vec![
            CcdVirtualPathCandidate {
                path_index: 5,
                score: 0, // non-virtual path -> filtered out
                adapter_key: (0, 1),
                target_id: 1,
            },
            CcdVirtualPathCandidate {
                path_index: 3,
                score: 6, // MttVDD duplicate source for same target_id=10
                adapter_key: (0, 2),
                target_id: 10,
            },
            CcdVirtualPathCandidate {
                path_index: 1,
                score: 10, // exact preferred_device match on target_id=10
                adapter_key: (0, 2),
                target_id: 10,
            },
            CcdVirtualPathCandidate {
                path_index: 4,
                score: 8, // secondary SudoVDA target_id=20
                adapter_key: (0, 3),
                target_id: 20,
            },
            CcdVirtualPathCandidate {
                path_index: 2,
                score: 2, // generic indirect virtual fallback target_id=30
                adapter_key: (0, 4),
                target_id: 30,
            },
        ];

        let ranked = rank_ccd_virtual_path_candidates(candidates);
        assert_eq!(
            ranked
                .iter()
                .map(|c| (c.path_index, c.score, c.target_id))
                .collect::<Vec<_>>(),
            vec![(1, 10, 10), (4, 8, 20), (2, 2, 30)]
        );
    }

    #[test]
    fn portrait_set_orientation_mode_apply_plan_falls_back_across_placement_rotation_and_hz() {
        // Driver only exposes landscape modes + one 60Hz rotated portrait fallback:
        let modes = vec![
            DisplayModeCandidate {
                width: 2960,
                height: 1848,
                refresh_hz: 120,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
            DisplayModeCandidate {
                width: 1080,
                height: 1920,
                refresh_hz: 60,
                orientation_raw: DMDO_90_RAW,
            },
        ];
        let spec = VirtualDisplaySpec {
            width: 1848,
            height: 2960,
            refresh_hz: 120,
            scale: 2,
            orientation: Orientation::Portrait,
            placement: DisplayPlacement::Corner,
        }
        .normalized();
        let main_bounds = (0, 0, 2560, 1440);
        let plan = build_mode_apply_plan(&modes, spec, main_bounds, (2560, 0), true);

        // Primary picks the exact enumerated portrait candidate (1080x1920@60 DMDO_90) at Corner,
        // then tries 1px Corner contact, flush Right, and alternate rotation DMDO_270 at Right.
        assert_eq!(plan[0].width, 1080);
        assert_eq!(plan[0].height, 1920);
        assert_eq!(plan[0].orientation_raw, DMDO_90_RAW);
        assert_eq!((plan[0].pos_x, plan[0].pos_y), (2560, 1440));
        assert_eq!((plan[1].pos_x, plan[1].pos_y), (2559, 1440));
        assert_eq!((plan[2].pos_x, plan[2].pos_y), (2560, 0));
        assert!(
            plan.iter()
                .any(|s| s.orientation_raw == DMDO_270_RAW && s.pos_x == 2560 && s.pos_y == 0),
            "portrait plan must include DMDO_270 fallback at flush Right: {plan:?}"
        );

        // Landscape-only driver (Parsec VDD / IddSampleDriver without rotated mode list):
        let landscape_only = vec![DisplayModeCandidate {
            width: 2960,
            height: 1848,
            refresh_hz: 120,
            orientation_raw: DMDO_DEFAULT_RAW,
        }];
        let rotated_plan =
            build_mode_apply_plan(&landscape_only, spec, main_bounds, (2560, 0), true);
        assert_eq!(rotated_plan[0].width, 1848);
        assert_eq!(rotated_plan[0].height, 2960);
        assert_eq!(rotated_plan[0].refresh_hz, 120);
        assert_eq!(rotated_plan[0].orientation_raw, DMDO_90_RAW);
        assert!(
            rotated_plan
                .iter()
                .any(|s| s.width == 1848 && s.height == 2960 && s.orientation_raw == DMDO_270_RAW),
            "landscape-only portrait rotation must include DMDO_270 fallback"
        );
        assert!(
            rotated_plan
                .iter()
                .any(|s| s.width == 1848 && s.height == 2960 && s.refresh_hz == 60),
            "120Hz rotated portrait plan must include 60Hz rotated fallback"
        );

        // Verify no-op DEVMODE short-circuit check matches exact 6-tuple and rejects any delta.
        assert!(devmode_already_matches(
            1848,
            2960,
            120,
            2560,
            0,
            DMDO_90_RAW,
            1848,
            2960,
            120,
            2560,
            0,
            DMDO_90_RAW
        ));
        assert!(!devmode_already_matches(
            1848,
            2960,
            120,
            2560,
            0,
            DMDO_90_RAW,
            1848,
            2960,
            60,
            2560,
            0,
            DMDO_90_RAW
        ));
    }
}
