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
/// 2. Evacuates stranded windows from the leased virtual monitor and clears
///    `pending_window_evacuation` ONLY when `evacuate_windows` verifies clean evacuation.
/// 3. If `pending_detach` is set and [`can_safely_reclaim_lease_detach`] passes, detaches the VDD
///    and clears `pending_detach` / `pending_mode_restore` / `pending_dpi_restore` ONLY after
///    `probe_monitors()` confirms the device actually disappeared from live topology.
/// 4. Otherwise restores mode & DPI from `original_snapshot`, verifying actual live monitor rect
///    matches before clearing `pending_mode_restore`.
#[allow(clippy::too_many_arguments)]
pub fn reconcile_single_lease_with_ops<FProbe, FEvac, FDetach, FMode, FDpi>(
    lease: &DisplayLease,
    desktop_unavailable: bool,
    mut probe_monitors: FProbe,
    mut evacuate_windows: FEvac,
    mut detach_vdd: FDetach,
    mut restore_mode: FMode,
    mut restore_dpi: FDpi,
) -> (LeaseReclaimOutcome, Option<DisplayLease>)
where
    FProbe: FnMut() -> Vec<MonitorDescriptor>,
    FEvac: FnMut(&DisplayLease, &[MonitorDescriptor]) -> bool,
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

/// Recovers all orphaned or `PendingRetry` leases stored at `path`, skipping any device currently
/// owned by a live active session (`exclude_active_device`) or alive `owner_pid` in `Active` state.
#[allow(clippy::too_many_arguments)]
pub fn recover_orphaned_leases_at_with_ops<FAlive, FProbe, FEvac, FDetach, FMode, FDpi>(
    path: &Path,
    exclude_active_device: Option<&str>,
    desktop_unavailable: bool,
    mut is_pid_alive: FAlive,
    mut probe_monitors: FProbe,
    mut evacuate_windows: FEvac,
    mut detach_vdd: FDetach,
    mut restore_mode: FMode,
    mut restore_dpi: FDpi,
) -> LeaseReclaimOutcome
where
    FAlive: FnMut(u32) -> bool,
    FProbe: FnMut() -> Vec<MonitorDescriptor>,
    FEvac: FnMut(&DisplayLease, &[MonitorDescriptor]) -> bool,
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
        let (outcome, next_opt) = reconcile_single_lease_with_ops(
            &lease,
            desktop_unavailable,
            &mut probe_monitors,
            &mut evacuate_windows,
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
}
