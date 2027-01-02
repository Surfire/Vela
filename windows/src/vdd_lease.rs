//! Crash-safe write-before-mutate `DisplayLease` store and self-healing VDD reclaim state machine.
//!
//! Design invariants (D4):
//! 1. **Write-before-mutate**: Every VDD attach/re-attach, mode change, or DPI change atomically
//!    persists a `DisplayLease` BEFORE invoking Win32 CCD/GDI mutation APIs, eliminating crash
//!    windows where an attached or resized virtual display could be orphaned.
//! 2. **Zero collateral damage**: Never detaches a physical display, primary display, sole
//!    remaining display, or a user's pre-existing virtual display (`created_by_vela == false`).
//! 3. **Hot-reconnect handover**: Monotonic `generation` prevents an old superseded session's
//!    disconnect teardown from detaching a VDD already handed over to a newly connected session.
//! 4. **End-state verification & non-blocking retry**: Each `pending_*` flag clears ONLY after live
//!    topology/window verification succeeds; locked or unresponsive states stay `PendingRetry` on
//!    disk for automatic retry on unlock (`WTS_SESSION_UNLOCK`) or `WM_DISPLAYCHANGE`, never
//!    exceeding SCM's 3-second shutdown budget.

use crate::config;
use crate::display::MonitorDescriptor;
use crate::display::vdd::{DisplaySnapshot, can_safely_detach_virtual_display};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use tracing::{info, warn};

/// Current on-disk schema version for `vdd-display-lease.json`.
pub const DISPLAY_LEASE_STORE_VERSION: u32 = 1;

/// Placeholder store key used while a `PendingAttach` lease is persisted BEFORE re-attaching a
/// detached virtual display (replaced atomically by the normalized device key once online).
pub const PENDING_ATTACH_LEASE_KEY: &str = "__PENDING_ATTACH__";

/// Lifecycle state of one persisted [`DisplayLease`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayLeaseStatus {
    /// Persisted atomically BEFORE calling CCD/GDI re-attach (closes pre-attach crash window).
    PendingAttach,
    /// Display is actively leased by a live Vela session.
    Active,
    /// Ordered disconnect teardown is in progress.
    Releasing,
    /// One or more reclaim steps failed (e.g. desktop locked or display busy); retained for retry.
    PendingRetry,
}

/// Saved pre-promotion desktop origin and primary flag for a single monitor so Vela can
/// restore the exact multi-monitor layout after temporarily promoting a virtual display to primary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedMonitorPosition {
    pub device_name: String,
    pub pos_x: i32,
    pub pos_y: i32,
    pub is_primary: bool,
}

/// Persistent write-before-mutate lease describing a single display owned or mutated by Vela.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayLease {
    pub lease_id: String,
    pub generation: u64,
    pub owner_pid: u32,
    #[serde(default)]
    pub wts_session_id: Option<u32>,
    #[serde(default)]
    pub stable_device_id: String,
    pub device_name: String,
    /// True strictly when Vela attached/re-attached this virtual display (or adopted a prior
    /// Vela-created lease). False for a user's pre-existing virtual monitor or physical monitor.
    #[serde(default)]
    pub created_by_vela: bool,
    /// True strictly when auto-detach on disconnect/orphan recovery is permitted for this lease.
    #[serde(default)]
    pub auto_detach_allowed: bool,
    /// Virtual display device names that were ALREADY online before Vela attempted re-attach
    /// (ensures crash recovery of a `PendingAttach` lease never touches a user's pre-existing VDD).
    #[serde(default)]
    pub pre_existing_virtual_devices: Vec<String>,
    #[serde(default)]
    pub original_snapshot: Option<DisplaySnapshot>,
    /// Original Windows primary monitor device name persisted BEFORE promoting the virtual display
    /// to temporary primary (`virtual_display_as_primary`).
    #[serde(default)]
    pub original_primary_device: Option<String>,
    /// Original desktop positions of all active monitors persisted BEFORE primary promotion.
    #[serde(default)]
    pub original_monitor_positions: Vec<SavedMonitorPosition>,
    /// True strictly when Vela temporarily promoted this display to Windows primary and MUST
    /// restore `original_primary_device` BEFORE detaching or restoring display mode.
    #[serde(default)]
    pub pending_primary_restore: bool,
    /// True strictly when Vela auto-enabled Windows Advanced Color (HDR) on this virtual display
    /// and MUST restore `original_hdr_enabled` BEFORE primary restore, detach, or mode restore.
    #[serde(default)]
    pub pending_hdr_restore: bool,
    /// Original Windows Advanced Color (HDR) enabled state persisted write-before-mutate.
    #[serde(default)]
    pub original_hdr_enabled: Option<bool>,
    pub status: DisplayLeaseStatus,
    #[serde(default)]
    pub pending_window_evacuation: bool,
    #[serde(default)]
    pub pending_mode_restore: bool,
    #[serde(default)]
    pub pending_dpi_restore: bool,
    #[serde(default)]
    pub pending_detach: bool,
    #[serde(default)]
    pub updated_unix_ms: u64,
}

impl DisplayLease {
    pub fn has_any_pending(&self) -> bool {
        self.pending_window_evacuation
            || self.pending_hdr_restore
            || self.pending_primary_restore
            || self.pending_mode_restore
            || self.pending_dpi_restore
            || self.pending_detach
    }

    pub fn store_key(&self) -> String {
        let trimmed = self.device_name.trim();
        if trimmed.is_empty() {
            PENDING_ATTACH_LEASE_KEY.to_string()
        } else {
            trimmed.to_ascii_uppercase()
        }
    }
}

/// On-disk store persisted atomically in `vdd-display-lease.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayLeaseStore {
    pub version: u32,
    pub leases: BTreeMap<String, DisplayLease>,
}

/// Outcome of executing ordered reclaim on one or more [`DisplayLease`] entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaseReclaimOutcome {
    /// No eligible pending leases existed.
    NothingPending,
    /// Every pending step succeeded and passed end-state verification; lease cleared from disk.
    Complete,
    /// Some steps cleared while others remain pending on disk for retry.
    Partial,
    /// Reclaim deferred (e.g. desktop locked/unresponsive or Win32 error); lease kept on disk.
    Deferred,
}

/// Loads all persisted [`DisplayLease`] entries from `path`.
pub fn load_display_leases_from(path: &Path) -> BTreeMap<String, DisplayLease> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let Ok(store) = serde_json::from_str::<DisplayLeaseStore>(&raw) else {
        return BTreeMap::new();
    };
    let mut normalized = BTreeMap::new();
    for (k, lease) in store.leases {
        let key = if !lease.device_name.trim().is_empty() {
            lease.device_name.trim().to_ascii_uppercase()
        } else if !k.trim().is_empty() {
            k.trim().to_ascii_uppercase()
        } else {
            PENDING_ATTACH_LEASE_KEY.to_string()
        };
        normalized.insert(key, lease);
    }
    normalized
}

/// Persists `leases` atomically to `path` using hardened DACLs, removing `path` when empty.
pub fn save_display_leases_to(
    path: &Path,
    leases: &BTreeMap<String, DisplayLease>,
) -> anyhow::Result<()> {
    if leases.is_empty() {
        let _ = std::fs::remove_file(path);
        return Ok(());
    }
    let store = DisplayLeaseStore {
        version: DISPLAY_LEASE_STORE_VERSION,
        leases: leases.clone(),
    };
    let json = serde_json::to_string_pretty(&store)?;
    config::write_file_atomic_hardened(path, format!("{json}\n").as_bytes())
}

/// Atomically upserts `lease` into `path` (removing any stale `PENDING_ATTACH_LEASE_KEY` when
/// committing a concrete device name).
pub fn upsert_display_lease_at(path: &Path, lease: &DisplayLease) -> anyhow::Result<()> {
    let mut map = load_display_leases_from(path);
    let key = lease.store_key();
    if key != PENDING_ATTACH_LEASE_KEY {
        map.remove(PENDING_ATTACH_LEASE_KEY);
    }
    map.insert(key, lease.clone());
    save_display_leases_to(path, &map)
}

/// Removes one lease entry by normalized device name (or `PENDING_ATTACH_LEASE_KEY`) from `path`.
pub fn remove_display_lease_at(path: &Path, device_or_key: &str) {
    let mut map = load_display_leases_from(path);
    let key = device_or_key.trim().to_ascii_uppercase();
    if map.remove(&key).is_none() {
        if map.is_empty() {
            let _ = std::fs::remove_file(path);
        }
        return;
    }
    if let Err(err) = save_display_leases_to(path, &map) {
        warn!(
            "Failed to persist DisplayLease store after removing '{}': {err:#}",
            key
        );
    }
}

/// Strict safety gate verifying whether detaching the display referenced by `lease` is allowed.
///
/// Enforces ALL invariants:
/// 1. Lease MUST have been created/attached by Vela (`created_by_vela == true`) — NEVER detaches
///    a user's pre-existing virtual display.
/// 2. Lease MUST explicitly permit auto-detach (`auto_detach_allowed == true`).
/// 3. Live topology MUST satisfy [`can_safely_detach_virtual_display`] (at least 2 monitors,
///    target is virtual, target is NOT primary).
pub fn can_safely_reclaim_lease_detach(
    lease: &DisplayLease,
    live_monitors: &[MonitorDescriptor],
) -> bool {
    if !lease.created_by_vela || !lease.auto_detach_allowed {
        return false;
    }
    can_safely_detach_virtual_display(&lease.device_name, live_monitors)
}

/// Checks whether a live monitor descriptor matches the original restored mode geometry.
pub fn monitor_matches_restored_snapshot(
    snap: &DisplaySnapshot,
    live_monitors: &[MonitorDescriptor],
) -> bool {
    live_monitors.iter().any(|m| {
        m.device_name.eq_ignore_ascii_case(&snap.device_name)
            && u32::from(m.width) == snap.width
            && u32::from(m.height) == snap.height
            && m.left == snap.pos_x
            && m.top == snap.pos_y
    })
}

/// Resolves the concrete virtual display device for a `PendingAttach` orphan lease (written right
/// before a crash during CCD/GDI re-attach) without ever touching any pre-existing virtual display.
pub fn resolve_pending_attach_orphan_device(
    lease: &DisplayLease,
    live_monitors: &[MonitorDescriptor],
) -> Option<String> {
    if !lease.device_name.trim().is_empty() {
        return Some(lease.device_name.clone());
    }
    live_monitors
        .iter()
        .find(|m| {
            m.is_virtual
                && !m.is_primary
                && !lease
                    .pre_existing_virtual_devices
                    .iter()
                    .any(|pre| pre.eq_ignore_ascii_case(&m.device_name))
        })
        .map(|m| m.device_name.clone())
}

/// Executes ordered, verified reclaim for a single [`DisplayLease`]:
/// 1. If `desktop_unavailable` (e.g. locked / unresponsive), retains all pending flags (`PendingRetry`).
/// 2. Step 1: Evacuates stranded windows from the leased virtual monitor and clears
///    `pending_window_evacuation` ONLY when `evacuate_windows` verifies clean evacuation.
/// 3. Step 1.25: If `pending_hdr_restore` is set, restores `original_hdr_enabled` on the virtual
///    display STRICTLY BEFORE `pending_primary_restore` and `pending_detach`, verifying live
///    end-state via `restore_hdr` before clearing `pending_hdr_restore`. If restore fails or cannot
///    be verified, marks `PendingRetry` and returns `Deferred`.
/// 4. Step 1.5: If `pending_primary_restore` is set, restores the original Windows primary monitor
///    and multi-monitor layout STRICTLY BEFORE `pending_detach` and `pending_mode_restore`,
///    re-probing `probe_monitors()` to verify `original_primary_device` is actually primary (or
///    no longer present) before clearing `pending_primary_restore`. If restore fails, marks
///    `PendingRetry` and returns `Deferred` — never detaching while the VDD is still primary.
/// 5. Step 2: If `pending_detach` is set and [`can_safely_reclaim_lease_detach`] passes, detaches
///    the VDD and clears `pending_detach` / `pending_mode_restore` / `pending_dpi_restore` ONLY
///    after `probe_monitors()` confirms the device actually disappeared from live topology.
/// 6. Step 3: Otherwise restores mode & DPI from `original_snapshot`, verifying actual live
///    monitor rect matches before clearing `pending_mode_restore`.
#[allow(clippy::too_many_arguments)]
pub fn reclaim_lease_ordered<FProbe, FEvac, FRestoreHdr, FRestorePrimary, FDetach, FMode, FDpi>(
    lease: &DisplayLease,
    desktop_unavailable: bool,
    mut probe_monitors: FProbe,
    mut evacuate_windows: FEvac,
    mut restore_hdr: FRestoreHdr,
    mut restore_primary: FRestorePrimary,
    mut detach_vdd: FDetach,
    mut restore_mode: FMode,
    mut restore_dpi: FDpi,
) -> (LeaseReclaimOutcome, Option<DisplayLease>)
where
    FProbe: FnMut() -> Vec<MonitorDescriptor>,
    FEvac: FnMut(&DisplayLease, &[MonitorDescriptor]) -> bool,
    FRestoreHdr: FnMut(&DisplayLease, bool) -> bool,
    FRestorePrimary: FnMut(&DisplayLease, &[MonitorDescriptor]) -> bool,
    FDetach: FnMut(&DisplayLease) -> bool,
    FMode: FnMut(&DisplaySnapshot) -> Result<(), i32>,
    FDpi: FnMut(&DisplaySnapshot, i32) -> bool,
{
    let mut next = lease.clone();
    next.updated_unix_ms = config::current_unix_ms();

    if desktop_unavailable {
        next.status = DisplayLeaseStatus::PendingRetry;
        return (LeaseReclaimOutcome::Deferred, Some(next));
    }

    let mut live_monitors = probe_monitors();

    // Resolve crash-interrupted PendingAttach lease against live monitors.
    if next.status == DisplayLeaseStatus::PendingAttach && next.device_name.trim().is_empty() {
        match resolve_pending_attach_orphan_device(&next, &live_monitors) {
            Some(dev) => {
                next.device_name = dev;
            }
            None => {
                // Re-attach never surfaced a new virtual monitor before crash -> clean no-op.
                return (LeaseReclaimOutcome::Complete, None);
            }
        }
    }

    if !next.has_any_pending() {
        return (LeaseReclaimOutcome::Complete, None);
    }

    let mut any_progressed = false;

    // Step 1: Window evacuation while virtual monitor bounds are still live.
    if next.pending_window_evacuation {
        let target_still_active = live_monitors
            .iter()
            .any(|m| m.device_name.eq_ignore_ascii_case(&next.device_name));
        if !target_still_active || evacuate_windows(&next, &live_monitors) {
            next.pending_window_evacuation = false;
            any_progressed = true;
        } else {
            warn!(
                "DisplayLease '{}': window evacuation deferred/unverified; skipping detach until windows clear",
                next.device_name
            );
            next.status = DisplayLeaseStatus::PendingRetry;
            return (LeaseReclaimOutcome::Deferred, Some(next));
        }
    }

    // Step 1.25: Restore original HDR state STRICTLY BEFORE primary restore & detach while the
    // virtual display target is still attached and addressable via CCD.
    if next.pending_hdr_restore {
        let target_still_active = live_monitors
            .iter()
            .any(|m| m.device_name.eq_ignore_ascii_case(&next.device_name));
        if !target_still_active {
            next.pending_hdr_restore = false;
            next.original_hdr_enabled = None;
            any_progressed = true;
        } else if let Some(orig_hdr) = next.original_hdr_enabled {
            if restore_hdr(&next, orig_hdr) {
                next.pending_hdr_restore = false;
                next.original_hdr_enabled = None;
                any_progressed = true;
            } else {
                warn!(
                    "DisplayLease '{}': HDR restore to enabled={} failed/unverified; deferring primary restore & detach",
                    next.device_name, orig_hdr
                );
                next.status = DisplayLeaseStatus::PendingRetry;
                return (LeaseReclaimOutcome::Deferred, Some(next));
            }
        } else {
            next.pending_hdr_restore = false;
            any_progressed = true;
        }
    }

    // Step 1.5: Restore original primary monitor STRICTLY BEFORE pending_detach and mode restore.
    if next.pending_primary_restore {
        let orig_primary_opt = next
            .original_primary_device
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        match orig_primary_opt {
            None => {
                next.pending_primary_restore = false;
                next.original_primary_device = None;
                next.original_monitor_positions.clear();
                any_progressed = true;
            }
            Some(orig_primary) => {
                let already_satisfied = match live_monitors
                    .iter()
                    .find(|m| m.device_name.eq_ignore_ascii_case(&orig_primary))
                {
                    Some(m) => m.is_primary,
                    None => true, // Original physical primary is no longer present in live monitors.
                };
                if already_satisfied {
                    next.pending_primary_restore = false;
                    next.original_primary_device = None;
                    next.original_monitor_positions.clear();
                    any_progressed = true;
                } else if restore_primary(&next, &live_monitors) {
                    live_monitors = probe_monitors();
                    let confirmed_restored = match live_monitors
                        .iter()
                        .find(|m| m.device_name.eq_ignore_ascii_case(&orig_primary))
                    {
                        Some(m) => m.is_primary,
                        None => true,
                    };
                    if confirmed_restored {
                        next.pending_primary_restore = false;
                        next.original_primary_device = None;
                        next.original_monitor_positions.clear();
                        any_progressed = true;
                    } else {
                        warn!(
                            "DisplayLease '{}': primary restore returned ok but '{}' is still not primary in live topology; deferring detach/restore",
                            next.device_name, orig_primary
                        );
                        next.status = DisplayLeaseStatus::PendingRetry;
                        return (LeaseReclaimOutcome::Deferred, Some(next));
                    }
                } else {
                    warn!(
                        "DisplayLease '{}': failed to restore original primary '{}'; deferring detach/restore until primary is restored",
                        next.device_name, orig_primary
                    );
                    next.status = DisplayLeaseStatus::PendingRetry;
                    return (LeaseReclaimOutcome::Deferred, Some(next));
                }
            }
        }
    }

    // Step 2: Scoped auto-detach (strictly for Vela-created, non-primary, non-sole VDD).
    if next.pending_detach {
        let target_still_active = live_monitors
            .iter()
            .any(|m| m.device_name.eq_ignore_ascii_case(&next.device_name));
        if !target_still_active {
            // Already detached!
            next.pending_detach = false;
            next.pending_mode_restore = false;
            next.pending_dpi_restore = false;
            any_progressed = true;
        } else if can_safely_reclaim_lease_detach(&next, &live_monitors) {
            if detach_vdd(&next) {
                live_monitors = probe_monitors();
                let confirmed_gone = !live_monitors
                    .iter()
                    .any(|m| m.device_name.eq_ignore_ascii_case(&next.device_name));
                if confirmed_gone {
                    next.pending_detach = false;
                    next.pending_mode_restore = false;
                    next.pending_dpi_restore = false;
                    any_progressed = true;
                } else {
                    warn!(
                        "DisplayLease '{}': detach returned ok but monitor still present in live topology; keeping pending_detach",
                        next.device_name
                    );
                }
            }
        } else {
            // Safety invariant forbids detaching (e.g. primary, sole monitor, or user's pre-existing VDD).
            // Clear pending_detach and fall through to safe mode/DPI restore only!
            info!(
                "DisplayLease '{}': auto-detach disallowed by safety guard (created_by_vela={}, auto_detach_allowed={}); falling back to mode/DPI restore only",
                next.device_name, next.created_by_vela, next.auto_detach_allowed
            );
            next.pending_detach = false;
            any_progressed = true;
        }
    }

    // Step 3: Mode & DPI restore when not detached.
    if let Some(ref snap) = next.original_snapshot.clone() {
        if next.pending_mode_restore && restore_mode(snap).is_ok() {
            live_monitors = probe_monitors();
            if live_monitors.is_empty() || monitor_matches_restored_snapshot(snap, &live_monitors) {
                next.pending_mode_restore = false;
                any_progressed = true;
            } else {
                warn!(
                    "DisplayLease '{}': mode restore returned ok but live monitor geometry did not match baseline; retaining pending_mode_restore",
                    next.device_name
                );
            }
        }
        if next.pending_dpi_restore {
            match snap.dpi_scale_rel {
                Some(orig_rel) => {
                    if restore_dpi(snap, orig_rel) {
                        next.pending_dpi_restore = false;
                        any_progressed = true;
                    }
                }
                None => {
                    next.pending_dpi_restore = false;
                    any_progressed = true;
                }
            }
        }
    } else {
        next.pending_mode_restore = false;
        next.pending_dpi_restore = false;
    }

    if !next.has_any_pending() {
        (LeaseReclaimOutcome::Complete, None)
    } else {
        next.status = DisplayLeaseStatus::PendingRetry;
        let outcome = if any_progressed {
            LeaseReclaimOutcome::Partial
        } else {
            LeaseReclaimOutcome::Deferred
        };
        (outcome, Some(next))
    }
}

/// Backward-compatible wrapper around [`reclaim_lease_ordered`] for callers without a custom
/// HDR-restore hook.
#[allow(clippy::too_many_arguments)]
pub fn reconcile_single_lease_with_primary_ops<
    FProbe,
    FEvac,
    FRestorePrimary,
    FDetach,
    FMode,
    FDpi,
>(
    lease: &DisplayLease,
    desktop_unavailable: bool,
    probe_monitors: FProbe,
    evacuate_windows: FEvac,
    restore_primary: FRestorePrimary,
    detach_vdd: FDetach,
    restore_mode: FMode,
    restore_dpi: FDpi,
) -> (LeaseReclaimOutcome, Option<DisplayLease>)
where
    FProbe: FnMut() -> Vec<MonitorDescriptor>,
    FEvac: FnMut(&DisplayLease, &[MonitorDescriptor]) -> bool,
    FRestorePrimary: FnMut(&DisplayLease, &[MonitorDescriptor]) -> bool,
    FDetach: FnMut(&DisplayLease) -> bool,
    FMode: FnMut(&DisplaySnapshot) -> Result<(), i32>,
    FDpi: FnMut(&DisplaySnapshot, i32) -> bool,
{
    reclaim_lease_ordered(
        lease,
        desktop_unavailable,
        probe_monitors,
        evacuate_windows,
        |_lease, _orig_hdr| true,
        restore_primary,
        detach_vdd,
        restore_mode,
        restore_dpi,
    )
}

/// Backward-compatible wrapper around [`reclaim_lease_ordered`] for callers without custom HDR or
/// primary-restore hooks.
#[allow(clippy::too_many_arguments)]
pub fn reconcile_single_lease_with_ops<FProbe, FEvac, FDetach, FMode, FDpi>(
    lease: &DisplayLease,
    desktop_unavailable: bool,
    probe_monitors: FProbe,
    evacuate_windows: FEvac,
    detach_vdd: FDetach,
    restore_mode: FMode,
    restore_dpi: FDpi,
) -> (LeaseReclaimOutcome, Option<DisplayLease>)
where
    FProbe: FnMut() -> Vec<MonitorDescriptor>,
    FEvac: FnMut(&DisplayLease, &[MonitorDescriptor]) -> bool,
    FDetach: FnMut(&DisplayLease) -> bool,
    FMode: FnMut(&DisplaySnapshot) -> Result<(), i32>,
    FDpi: FnMut(&DisplaySnapshot, i32) -> bool,
{
    reclaim_lease_ordered(
        lease,
        desktop_unavailable,
        probe_monitors,
        evacuate_windows,
        |_lease, _orig_hdr| true,
        |_lease, _live| true,
        detach_vdd,
        restore_mode,
        restore_dpi,
    )
}

/// Recovers all orphaned or `PendingRetry` leases stored at `path` in strict ordered sequence
/// (evacuate -> HDR restore -> primary restore -> detach -> mode/DPI restore), skipping any device
/// currently owned by a live active session (`exclude_active_device`) or alive `owner_pid` in
/// `Active` state.
#[allow(clippy::too_many_arguments)]
pub fn recover_orphaned_leases_at_ordered<
    FAlive,
    FProbe,
    FEvac,
    FRestoreHdr,
    FRestorePrimary,
    FDetach,
    FMode,
    FDpi,
>(
    path: &Path,
    exclude_active_device: Option<&str>,
    desktop_unavailable: bool,
    mut is_pid_alive: FAlive,
    mut probe_monitors: FProbe,
    mut evacuate_windows: FEvac,
    mut restore_hdr: FRestoreHdr,
    mut restore_primary: FRestorePrimary,
    mut detach_vdd: FDetach,
    mut restore_mode: FMode,
    mut restore_dpi: FDpi,
) -> LeaseReclaimOutcome
where
    FAlive: FnMut(u32) -> bool,
    FProbe: FnMut() -> Vec<MonitorDescriptor>,
    FEvac: FnMut(&DisplayLease, &[MonitorDescriptor]) -> bool,
    FRestoreHdr: FnMut(&DisplayLease, bool) -> bool,
    FRestorePrimary: FnMut(&DisplayLease, &[MonitorDescriptor]) -> bool,
    FDetach: FnMut(&DisplayLease) -> bool,
    FMode: FnMut(&DisplaySnapshot) -> Result<(), i32>,
    FDpi: FnMut(&DisplaySnapshot, i32) -> bool,
{
    let leases = load_display_leases_from(path);
    if leases.is_empty() {
        return LeaseReclaimOutcome::NothingPending;
    }
    let exclude_key = exclude_active_device.map(|s| s.trim().to_ascii_uppercase());

    let mut remaining = BTreeMap::new();
    let mut attempted = 0usize;
    let mut any_complete_or_partial = false;
    let mut any_left_pending = false;

    for (key, lease) in leases {
        if exclude_key.as_deref() == Some(key.as_str()) {
            remaining.insert(key, lease);
            continue;
        }
        // An Active lease owned by a DIFFERENT still-alive PID is not orphaned.
        let is_orphan = match lease.status {
            DisplayLeaseStatus::PendingRetry
            | DisplayLeaseStatus::Releasing
            | DisplayLeaseStatus::PendingAttach => true,
            DisplayLeaseStatus::Active => !is_pid_alive(lease.owner_pid),
        };
        if !is_orphan {
            remaining.insert(key, lease);
            continue;
        }

        attempted += 1;
        let (outcome, next_opt) = reclaim_lease_ordered(
            &lease,
            desktop_unavailable,
            &mut probe_monitors,
            &mut evacuate_windows,
            &mut restore_hdr,
            &mut restore_primary,
            &mut detach_vdd,
            &mut restore_mode,
            &mut restore_dpi,
        );
        match outcome {
            LeaseReclaimOutcome::Complete | LeaseReclaimOutcome::Partial => {
                any_complete_or_partial = true;
            }
            LeaseReclaimOutcome::Deferred | LeaseReclaimOutcome::NothingPending => {}
        }
        if let Some(rem) = next_opt {
            any_left_pending = true;
            remaining.insert(rem.store_key(), rem);
        }
    }

    if attempted == 0 {
        return LeaseReclaimOutcome::NothingPending;
    }

    if let Err(err) = save_display_leases_to(path, &remaining) {
        warn!(
            "Failed to persist updated DisplayLease store at {}: {err:#}",
            path.display()
        );
    }

    if !any_left_pending {
        LeaseReclaimOutcome::Complete
    } else if any_complete_or_partial {
        LeaseReclaimOutcome::Partial
    } else {
        LeaseReclaimOutcome::Deferred
    }
}

/// Backward-compatible wrapper around [`recover_orphaned_leases_at_ordered`] for callers without
/// a custom HDR-restore hook.
#[allow(clippy::too_many_arguments)]
pub fn recover_orphaned_leases_at_with_primary_ops<
    FAlive,
    FProbe,
    FEvac,
    FRestorePrimary,
    FDetach,
    FMode,
    FDpi,
>(
    path: &Path,
    exclude_active_device: Option<&str>,
    desktop_unavailable: bool,
    is_pid_alive: FAlive,
    probe_monitors: FProbe,
    evacuate_windows: FEvac,
    restore_primary: FRestorePrimary,
    detach_vdd: FDetach,
    restore_mode: FMode,
    restore_dpi: FDpi,
) -> LeaseReclaimOutcome
where
    FAlive: FnMut(u32) -> bool,
    FProbe: FnMut() -> Vec<MonitorDescriptor>,
    FEvac: FnMut(&DisplayLease, &[MonitorDescriptor]) -> bool,
    FRestorePrimary: FnMut(&DisplayLease, &[MonitorDescriptor]) -> bool,
    FDetach: FnMut(&DisplayLease) -> bool,
    FMode: FnMut(&DisplaySnapshot) -> Result<(), i32>,
    FDpi: FnMut(&DisplaySnapshot, i32) -> bool,
{
    recover_orphaned_leases_at_ordered(
        path,
        exclude_active_device,
        desktop_unavailable,
        is_pid_alive,
        probe_monitors,
        evacuate_windows,
        |_lease, _orig_hdr| true,
        restore_primary,
        detach_vdd,
        restore_mode,
        restore_dpi,
    )
}

/// Backward-compatible wrapper around [`recover_orphaned_leases_at_with_primary_ops`] for callers
/// without a custom primary-restore hook.
#[allow(clippy::too_many_arguments)]
pub fn recover_orphaned_leases_at_with_ops<FAlive, FProbe, FEvac, FDetach, FMode, FDpi>(
    path: &Path,
    exclude_active_device: Option<&str>,
    desktop_unavailable: bool,
    is_pid_alive: FAlive,
    probe_monitors: FProbe,
    evacuate_windows: FEvac,
    detach_vdd: FDetach,
    restore_mode: FMode,
    restore_dpi: FDpi,
) -> LeaseReclaimOutcome
where
    FAlive: FnMut(u32) -> bool,
    FProbe: FnMut() -> Vec<MonitorDescriptor>,
    FEvac: FnMut(&DisplayLease, &[MonitorDescriptor]) -> bool,
    FDetach: FnMut(&DisplayLease) -> bool,
    FMode: FnMut(&DisplaySnapshot) -> Result<(), i32>,
    FDpi: FnMut(&DisplaySnapshot, i32) -> bool,
{
    recover_orphaned_leases_at_with_primary_ops(
        path,
        exclude_active_device,
        desktop_unavailable,
        is_pid_alive,
        probe_monitors,
        evacuate_windows,
        |_lease, _live| true,
        detach_vdd,
        restore_mode,
        restore_dpi,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn mon(dev: &str, primary: bool, virt: bool, left: i32, w: u16, h: u16) -> MonitorDescriptor {
        MonitorDescriptor {
            device_name: dev.into(),
            adapter_string: if virt {
                "SudoMaker Virtual Display".into()
            } else {
                "Physical LCD".into()
            },
            is_primary: primary,
            is_virtual: virt,
            left,
            top: 0,
            width: w,
            height: h,
            scale: 1,
            refresh_hz: 60,
        }
    }

    fn sample_lease(dev: &str, created_by_vela: bool, auto_detach_allowed: bool) -> DisplayLease {
        DisplayLease {
            lease_id: "lease-1".into(),
            generation: 1,
            owner_pid: 999999,
            wts_session_id: Some(1),
            stable_device_id: "ccd:0:1:2".into(),
            device_name: dev.into(),
            created_by_vela,
            auto_detach_allowed,
            pre_existing_virtual_devices: Vec::new(),
            original_snapshot: Some(DisplaySnapshot {
                device_name: dev.into(),
                width: 1920,
                height: 1080,
                refresh_hz: 60,
                pos_x: 2560,
                pos_y: 0,
                orientation_raw: 0,
                dpi_scale_rel: Some(0),
                pending_mode_restore: true,
                pending_dpi_restore: true,
            }),
            original_primary_device: None,
            original_monitor_positions: Vec::new(),
            pending_primary_restore: false,
            pending_hdr_restore: false,
            original_hdr_enabled: None,
            status: DisplayLeaseStatus::Active,
            pending_window_evacuation: true,
            pending_mode_restore: true,
            pending_dpi_restore: true,
            pending_detach: created_by_vela && auto_detach_allowed,
            updated_unix_ms: 1,
        }
    }

    #[test]
    fn orphan_recovery_evacuates_and_detaches_vela_owned_vdd_after_crash() {
        let dir = std::env::temp_dir().join(format!(
            "vela-lease-test-orphan-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("vdd-display-lease.json");

        let lease = sample_lease(r"\\.\DISPLAY2", true, true);
        upsert_display_lease_at(&path, &lease).unwrap();

        let detached = Rc::new(RefCell::new(false));
        let evacuated = Rc::new(RefCell::new(false));
        let detached_probe = Rc::clone(&detached);
        let detached_op = Rc::clone(&detached);
        let evacuated_op = Rc::clone(&evacuated);

        let outcome = recover_orphaned_leases_at_with_ops(
            &path,
            None,
            false,
            |_pid| false, // crashed dead owner PID
            move || {
                if *detached_probe.borrow() {
                    vec![mon(r"\\.\DISPLAY1", true, false, 0, 2560, 1440)]
                } else {
                    vec![
                        mon(r"\\.\DISPLAY1", true, false, 0, 2560, 1440),
                        mon(r"\\.\DISPLAY2", false, true, 2560, 1260, 2800),
                    ]
                }
            },
            move |l, _| {
                assert_eq!(l.device_name, r"\\.\DISPLAY2");
                *evacuated_op.borrow_mut() = true;
                true
            },
            move |l| {
                assert_eq!(l.device_name, r"\\.\DISPLAY2");
                *detached_op.borrow_mut() = true;
                true
            },
            |_| Ok(()),
            |_, _| true,
        );

        assert_eq!(outcome, LeaseReclaimOutcome::Complete);
        assert!(*evacuated.borrow());
        assert!(*detached.borrow());
        assert!(!path.exists(), "completed lease file MUST be removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn never_detaches_physical_primary_sole_or_user_preexisting_virtual_display() {
        let primary_phys = mon(r"\\.\DISPLAY1", true, false, 0, 2560, 1440);
        let user_vdd = mon(r"\\.\DISPLAY2", false, true, 2560, 1920, 1080);
        let primary_vdd = mon(r"\\.\DISPLAY3", true, true, 0, 1920, 1080);

        // 1. User's pre-existing virtual display (created_by_vela == false) MUST NEVER detach!
        let pre_existing_lease = sample_lease(r"\\.\DISPLAY2", false, true);
        assert!(!can_safely_reclaim_lease_detach(
            &pre_existing_lease,
            &[primary_phys.clone(), user_vdd.clone()]
        ));

        // 2. Physical display MUST NEVER detach even if flags were corrupted.
        let phys_lease = sample_lease(r"\\.\DISPLAY1", true, true);
        assert!(!can_safely_reclaim_lease_detach(
            &phys_lease,
            &[primary_phys.clone(), user_vdd.clone()]
        ));

        // 3. Primary virtual display MUST NEVER detach.
        let prim_vdd_lease = sample_lease(r"\\.\DISPLAY3", true, true);
        assert!(!can_safely_reclaim_lease_detach(
            &prim_vdd_lease,
            &[primary_vdd.clone(), user_vdd.clone()]
        ));

        // 4. Sole remaining virtual display MUST NEVER detach.
        let sole_vdd_lease = sample_lease(r"\\.\DISPLAY2", true, true);
        assert!(!can_safely_reclaim_lease_detach(
            &sole_vdd_lease,
            &[user_vdd]
        ));
    }

    #[test]
    fn pending_attach_crash_recovery_skips_preexisting_user_vdd_and_reclaims_only_new_vdd() {
        let primary = mon(r"\\.\DISPLAY1", true, false, 0, 2560, 1440);
        let user_vdd = mon(r"\\.\DISPLAY2", false, true, 2560, 1920, 1080);
        let vela_vdd = mon(r"\\.\DISPLAY3", false, true, 4480, 1920, 1080);

        let pending = DisplayLease {
            lease_id: "pending-attach".into(),
            generation: 2,
            owner_pid: 4242,
            wts_session_id: Some(1),
            stable_device_id: String::new(),
            device_name: String::new(),
            created_by_vela: true,
            auto_detach_allowed: true,
            pre_existing_virtual_devices: vec![r"\\.\DISPLAY2".into()],
            original_snapshot: None,
            original_primary_device: None,
            original_monitor_positions: Vec::new(),
            pending_primary_restore: false,
            pending_hdr_restore: false,
            original_hdr_enabled: None,
            status: DisplayLeaseStatus::PendingAttach,
            pending_window_evacuation: true,
            pending_mode_restore: false,
            pending_dpi_restore: false,
            pending_detach: true,
            updated_unix_ms: 1,
        };

        assert_eq!(
            resolve_pending_attach_orphan_device(
                &pending,
                &[primary.clone(), user_vdd.clone(), vela_vdd.clone()]
            ),
            Some(r"\\.\DISPLAY3".to_string())
        );
        // When only user's pre-existing VDD is present, returns None (zero touch!).
        assert_eq!(
            resolve_pending_attach_orphan_device(&pending, &[primary, user_vdd]),
            None
        );
    }

    #[test]
    fn locked_desktop_defers_reclaim_and_retains_pending_lease_for_unlock_retry() {
        let dir = std::env::temp_dir().join(format!(
            "vela-lease-test-locked-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("vdd-display-lease.json");

        let lease = sample_lease(r"\\.\DISPLAY2", true, true);
        upsert_display_lease_at(&path, &lease).unwrap();

        let mut detach_called = false;
        let outcome = recover_orphaned_leases_at_with_ops(
            &path,
            None,
            true, // locked / unresponsive
            |_| false,
            || vec![mon(r"\\.\DISPLAY1", true, false, 0, 2560, 1440)],
            |_, _| true,
            |_| {
                detach_called = true;
                true
            },
            |_| Ok(()),
            |_, _| true,
        );

        assert_eq!(outcome, LeaseReclaimOutcome::Deferred);
        assert!(!detach_called);
        let retained = load_display_leases_from(&path);
        let entry = retained
            .get(r"\\.\DISPLAY2")
            .expect("lease must be retained");
        assert_eq!(entry.status, DisplayLeaseStatus::PendingRetry);
        assert!(entry.pending_window_evacuation);
        assert!(entry.pending_detach);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn primary_restore_runs_strictly_before_detach_and_verifies_live_primary() {
        let mut lease = sample_lease(r"\\.\DISPLAY6", true, true);
        lease.original_primary_device = Some(r"\\.\DISPLAY1".into());
        lease.original_monitor_positions = vec![
            SavedMonitorPosition {
                device_name: r"\\.\DISPLAY1".into(),
                pos_x: 0,
                pos_y: 0,
                is_primary: true,
            },
            SavedMonitorPosition {
                device_name: r"\\.\DISPLAY6".into(),
                pos_x: 3840,
                pos_y: 0,
                is_primary: false,
            },
        ];
        lease.pending_primary_restore = true;

        let events = Rc::new(RefCell::new(Vec::<&'static str>::new()));
        let primary_restored = Rc::new(RefCell::new(false));
        let detached = Rc::new(RefCell::new(false));

        let pr_probe = Rc::clone(&primary_restored);
        let det_probe = Rc::clone(&detached);
        let ev_evac = Rc::clone(&events);
        let ev_pr = Rc::clone(&events);
        let pr_op = Rc::clone(&primary_restored);
        let ev_det = Rc::clone(&events);
        let det_op = Rc::clone(&detached);

        let (outcome, rem) = reconcile_single_lease_with_primary_ops(
            &lease,
            false,
            move || {
                if *det_probe.borrow() {
                    vec![mon(r"\\.\DISPLAY1", true, false, 0, 3840, 2160)]
                } else if *pr_probe.borrow() {
                    vec![
                        mon(r"\\.\DISPLAY1", true, false, 0, 3840, 2160),
                        mon(r"\\.\DISPLAY6", false, true, 3840, 2560, 1600),
                    ]
                } else {
                    vec![
                        mon(r"\\.\DISPLAY6", true, true, 0, 2560, 1600),
                        mon(r"\\.\DISPLAY1", false, false, -3840, 3840, 2160),
                    ]
                }
            },
            move |_, _| {
                ev_evac.borrow_mut().push("evacuate");
                true
            },
            move |l, _| {
                assert_eq!(l.original_primary_device.as_deref(), Some(r"\\.\DISPLAY1"));
                ev_pr.borrow_mut().push("restore_primary");
                *pr_op.borrow_mut() = true;
                true
            },
            move |l| {
                assert_eq!(l.device_name, r"\\.\DISPLAY6");
                assert!(
                    !l.pending_primary_restore,
                    "pending_primary_restore must be cleared BEFORE detach executes"
                );
                ev_det.borrow_mut().push("detach");
                *det_op.borrow_mut() = true;
                true
            },
            |_| Ok(()),
            |_, _| true,
        );

        assert_eq!(outcome, LeaseReclaimOutcome::Complete);
        assert!(rem.is_none());
        assert_eq!(
            *events.borrow(),
            vec!["evacuate", "restore_primary", "detach"]
        );
    }

    #[test]
    fn failed_or_unverified_primary_restore_defers_and_never_detaches_primary_vdd() {
        let mut lease = sample_lease(r"\\.\DISPLAY6", true, true);
        lease.original_primary_device = Some(r"\\.\DISPLAY1".into());
        lease.pending_primary_restore = true;
        lease.pending_window_evacuation = false;
        assert!(lease.has_any_pending());

        // Case 1: restore_primary returns false -> Deferred + PendingRetry, detach NEVER called.
        let mut detach_called = false;
        let mut mode_called = false;
        let (outcome1, rem1) = reconcile_single_lease_with_primary_ops(
            &lease,
            false,
            || {
                vec![
                    mon(r"\\.\DISPLAY6", true, true, 0, 2560, 1600),
                    mon(r"\\.\DISPLAY1", false, false, -3840, 3840, 2160),
                ]
            },
            |_, _| true,
            |_, _| false,
            |_| {
                detach_called = true;
                true
            },
            |_| {
                mode_called = true;
                Ok(())
            },
            |_, _| true,
        );
        assert_eq!(outcome1, LeaseReclaimOutcome::Deferred);
        assert!(
            !detach_called,
            "MUST NEVER detach while VDD is still primary"
        );
        assert!(
            !mode_called,
            "MUST NEVER restore mode before primary restore verifies"
        );
        let rem1 = rem1.expect("lease must be kept for retry");
        assert_eq!(rem1.status, DisplayLeaseStatus::PendingRetry);
        assert!(rem1.pending_primary_restore);
        assert!(rem1.pending_detach);

        // Case 2: restore_primary returns true, but live probe shows DISPLAY1 is STILL NOT primary!
        let mut detach_called2 = false;
        let (outcome2, rem2) = reconcile_single_lease_with_primary_ops(
            &lease,
            false,
            || {
                vec![
                    mon(r"\\.\DISPLAY6", true, true, 0, 2560, 1600),
                    mon(r"\\.\DISPLAY1", false, false, -3840, 3840, 2160),
                ]
            },
            |_, _| true,
            |_, _| true,
            |_| {
                detach_called2 = true;
                true
            },
            |_| Ok(()),
            |_, _| true,
        );
        assert_eq!(outcome2, LeaseReclaimOutcome::Deferred);
        assert!(
            !detach_called2,
            "unverified primary restore must NEVER proceed to detach"
        );
        let rem2 = rem2.expect("lease must be retained when primary restore is unverified");
        assert_eq!(rem2.status, DisplayLeaseStatus::PendingRetry);
        assert!(rem2.pending_primary_restore);
    }

    #[test]
    fn primary_restore_clears_when_original_monitor_unplugged_and_legacy_lease_json_deserializes() {
        // Legacy JSON lacking primary-restore fields must deserialize cleanly with defaults.
        let legacy_json = r#"{
            "lease_id": "legacy-1",
            "generation": 1,
            "owner_pid": 1234,
            "device_name": "\\\\.\\DISPLAY2",
            "created_by_vela": true,
            "auto_detach_allowed": true,
            "status": "active",
            "pending_window_evacuation": false,
            "pending_mode_restore": false,
            "pending_dpi_restore": false,
            "pending_detach": false
        }"#;
        let mut parsed: DisplayLease = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.original_primary_device, None);
        assert!(parsed.original_monitor_positions.is_empty());
        assert!(!parsed.pending_primary_restore);
        assert!(!parsed.has_any_pending());

        // Setting ONLY pending_primary_restore makes has_any_pending() true.
        parsed.pending_primary_restore = true;
        parsed.original_primary_device = Some(r"\\.\DISPLAY1".into());
        assert!(parsed.has_any_pending());

        // If original physical primary disappeared (unplugged), pending_primary_restore clears
        // cleanly while sole-monitor safety guard prevents detaching the only remaining display.
        parsed.pending_detach = true;
        let mut detach_called = false;
        let (outcome, rem) = reconcile_single_lease_with_primary_ops(
            &parsed,
            false,
            || vec![mon(r"\\.\DISPLAY2", true, true, 0, 2560, 1600)],
            |_, _| true,
            |_, _| panic!("restore_primary must not be called when original primary is absent"),
            |_| {
                detach_called = true;
                true
            },
            |_| Ok(()),
            |_, _| true,
        );
        assert_eq!(outcome, LeaseReclaimOutcome::Complete);
        assert!(rem.is_none());
        assert!(!detach_called);
    }

    #[test]
    fn hdr_restore_runs_strictly_before_primary_restore_and_detach_and_defers_if_unverified() {
        let mut lease = sample_lease(r"\\.\DISPLAY6", true, true);
        lease.original_primary_device = Some(r"\\.\DISPLAY1".into());
        lease.pending_primary_restore = true;
        lease.pending_hdr_restore = true;
        lease.original_hdr_enabled = Some(false);
        assert!(lease.has_any_pending());

        // Case 1: Unverified HDR restore defers BEFORE primary restore & detach ever run.
        let mut primary_called = false;
        let mut detach_called = false;
        let (outcome_fail, rem_fail) = reclaim_lease_ordered(
            &lease,
            false,
            || {
                vec![
                    mon(r"\\.\DISPLAY6", true, true, 0, 2560, 1600),
                    mon(r"\\.\DISPLAY1", false, false, -3840, 3840, 2160),
                ]
            },
            |_, _| true,
            |_, orig_hdr| {
                assert!(!orig_hdr);
                false
            },
            |_, _| {
                primary_called = true;
                true
            },
            |_| {
                detach_called = true;
                true
            },
            |_| Ok(()),
            |_, _| true,
        );
        assert_eq!(outcome_fail, LeaseReclaimOutcome::Deferred);
        assert!(!primary_called, "primary restore must wait for HDR restore");
        assert!(!detach_called, "detach must wait for HDR restore");
        let rem_fail = rem_fail.expect("unverified HDR restore must stay pending");
        assert_eq!(rem_fail.status, DisplayLeaseStatus::PendingRetry);
        assert!(rem_fail.pending_hdr_restore);
        assert_eq!(rem_fail.original_hdr_enabled, Some(false));

        // Case 2: Successful HDR restore executes in exact order:
        // evacuate -> restore_hdr(false) -> restore_primary -> detach.
        let events = Rc::new(RefCell::new(Vec::<&'static str>::new()));
        let primary_restored = Rc::new(RefCell::new(false));
        let detached = Rc::new(RefCell::new(false));

        let pr_probe = Rc::clone(&primary_restored);
        let det_probe = Rc::clone(&detached);
        let ev_evac = Rc::clone(&events);
        let ev_hdr = Rc::clone(&events);
        let ev_pr = Rc::clone(&events);
        let pr_op = Rc::clone(&primary_restored);
        let ev_det = Rc::clone(&events);
        let det_op = Rc::clone(&detached);

        let (outcome_ok, rem_ok) = reclaim_lease_ordered(
            &lease,
            false,
            move || {
                if *det_probe.borrow() {
                    vec![mon(r"\\.\DISPLAY1", true, false, 0, 3840, 2160)]
                } else if *pr_probe.borrow() {
                    vec![
                        mon(r"\\.\DISPLAY1", true, false, 0, 3840, 2160),
                        mon(r"\\.\DISPLAY6", false, true, 3840, 2560, 1600),
                    ]
                } else {
                    vec![
                        mon(r"\\.\DISPLAY6", true, true, 0, 2560, 1600),
                        mon(r"\\.\DISPLAY1", false, false, -3840, 3840, 2160),
                    ]
                }
            },
            move |_, _| {
                ev_evac.borrow_mut().push("evacuate");
                true
            },
            move |l, orig_hdr| {
                assert_eq!(l.device_name, r"\\.\DISPLAY6");
                assert!(!orig_hdr);
                ev_hdr.borrow_mut().push("restore_hdr");
                true
            },
            move |l, _| {
                assert!(
                    !l.pending_hdr_restore,
                    "pending_hdr_restore must be cleared BEFORE primary restore"
                );
                ev_pr.borrow_mut().push("restore_primary");
                *pr_op.borrow_mut() = true;
                true
            },
            move |l| {
                assert!(!l.pending_hdr_restore);
                assert!(!l.pending_primary_restore);
                ev_det.borrow_mut().push("detach");
                *det_op.borrow_mut() = true;
                true
            },
            |_| Ok(()),
            |_, _| true,
        );

        assert_eq!(outcome_ok, LeaseReclaimOutcome::Complete);
        assert!(rem_ok.is_none());
        assert_eq!(
            *events.borrow(),
            vec!["evacuate", "restore_hdr", "restore_primary", "detach"]
        );
    }
}
