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
    is_rdp_session,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use tracing::{info, warn};
use vela_protocol::Orientation;

/// Persistent write-before-mutate `DisplayLease` & crash-safe VDD reclaim state machine.
#[path = "vdd_lease.rs"]
pub mod lease;

pub use lease::{
    DISPLAY_LEASE_STORE_VERSION, DisplayLease, DisplayLeaseStatus, DisplayLeaseStore,
    LeaseReclaimOutcome, PENDING_ATTACH_LEASE_KEY, SavedMonitorPosition,
    can_safely_reclaim_lease_detach, load_display_leases_from, monitor_matches_restored_snapshot,
    reclaim_lease_ordered, reconcile_single_lease_with_ops,
    reconcile_single_lease_with_primary_ops, recover_orphaned_leases_at_ordered,
    recover_orphaned_leases_at_with_ops, recover_orphaned_leases_at_with_primary_ops,
    remove_display_lease_at, resolve_pending_attach_orphan_device, save_display_leases_to,
    upsert_display_lease_at,
};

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

/// Default timeout budget for a single read-only background VDD health probe.
pub const VDD_PROBE_TIMEOUT_MS: u64 = 5_000;

/// Bounded retry backoff schedule (ms) used after manual refresh, post-guide return, or
/// `WM_DISPLAYCHANGE`. Stops immediately once a terminal healthy/actionable state is observed.
pub const VDD_RETRY_DELAYS_MS: &[u64] = &[0, 2_000, 5_000, 10_000];

/// Windows Session Manager registry key containing `PendingFileRenameOperations`.
pub const SESSION_MANAGER_REGISTRY_SUBKEY: &str =
    r"SYSTEM\CurrentControlSet\Control\Session Manager";

/// High-level readiness state of the Windows virtual display driver subsystem.
///
/// Shared contract consumed by both the Settings UI (`VELA-WIN-VDD-02`) and upcoming host health
/// panels (`VELA-WIN-HEALTH-03`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VddHealthState {
    /// Background read-only probe is currently in flight.
    Checking,
    /// Probe could not conclusively classify driver state (timeout, error, residue, RDP hide, or
    /// non-Windows platform). Never misrepresented as `missing` or `active`.
    #[default]
    Unknown,
    /// A real VDD driver is installed (adapter/devnode/RDP-class confirmed), but no virtual monitor
    /// is currently capture-ready on the desktop.
    Installed,
    /// A virtual monitor is online and passed geometry/`HMONITOR` capture-readiness checks.
    /// Does NOT claim a first video frame was captured or that an active session uses this monitor.
    Active,
    /// Complete read-only scan finished cleanly with no VDD driver, no pending reboot, no access
    /// denial, and no registry residue.
    Missing,
    /// Concrete OS evidence shows a VDD driver requires a Windows restart (`DN_NEED_RESTART`,
    /// `CM_PROB_NEED_RESTART`, or matching `PendingFileRenameOperations`).
    NeedReboot,
    /// Concrete OS evidence (`ERROR_ACCESS_DENIED` / `CR_ACCESS_DENIED`) blocked read-only driver
    /// inspection.
    AdminRequired,
}

/// Stable machine-readable reason code explaining a [`VddHealthState`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VddReasonCode {
    #[default]
    ProbePending,
    ProbeTimeout,
    ProbeError,
    ProbeUnsupportedPlatform,
    VirtualMonitorReady,
    VirtualMonitorNotReady,
    DriverInstalledDetached,
    DriverHiddenByRdp,
    RdpHidesTopology,
    DriverRegistryResidue,
    DevnodeNeedRestart,
    DevnodeProblem,
    AccessDenied,
    NoDriverFound,
}

/// Actionable next step surfaced to the user (and `VELA-WIN-HEALTH-03`) for the current VDD state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VddRecommendedAction {
    #[default]
    None,
    InstallDriver,
    RebootWindows,
    RequestAdminCheck,
    DisconnectRdp,
    RetryProbe,
    AttachOrConnect,
}

/// Structured, read-only health snapshot for the Windows virtual display driver.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VddHealthSnapshot {
    pub driver_kind: VddDriverKind,
    pub state: VddHealthState,
    pub reason_code: VddReasonCode,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_monitor: Option<String>,
    pub is_rdp: bool,
    pub capture_ready: bool,
    pub checked_generation: u64,
    pub recommended_action: VddRecommendedAction,
}

impl Default for VddHealthSnapshot {
    fn default() -> Self {
        Self::unknown_initial()
    }
}

impl VddHealthSnapshot {
    /// Initial placeholder snapshot before the first background probe completes.
    pub fn unknown_initial() -> Self {
        Self {
            driver_kind: VddDriverKind::None,
            state: VddHealthState::Unknown,
            reason_code: VddReasonCode::ProbePending,
            evidence: Vec::new(),
            active_monitor: None,
            is_rdp: false,
            capture_ready: false,
            checked_generation: 0,
            recommended_action: VddRecommendedAction::RetryProbe,
        }
    }

    /// Snapshot emitted while generation `generation` is actively probing.
    pub fn checking(generation: u64, is_rdp: bool) -> Self {
        Self {
            driver_kind: VddDriverKind::None,
            state: VddHealthState::Checking,
            reason_code: VddReasonCode::ProbePending,
            evidence: vec![format!("probe_started:gen={generation}")],
            active_monitor: None,
            is_rdp,
            capture_ready: false,
            checked_generation: generation,
            recommended_action: VddRecommendedAction::None,
        }
    }

    /// Snapshot emitted when a bounded background probe exceeds its timeout budget.
    pub fn probe_timeout(generation: u64, is_rdp: bool, timeout_ms: u64) -> Self {
        let mut evidence = vec![format!("probe_timeout:{timeout_ms}ms")];
        if is_rdp {
            evidence.push("rdp_session:SM_REMOTESESSION=1".to_string());
        }
        Self {
            driver_kind: VddDriverKind::None,
            state: VddHealthState::Unknown,
            reason_code: VddReasonCode::ProbeTimeout,
            evidence,
            active_monitor: None,
            is_rdp,
            capture_ready: false,
            checked_generation: generation,
            recommended_action: VddRecommendedAction::RetryProbe,
        }
    }

    /// Snapshot emitted when a background probe fails unexpectedly.
    pub fn probe_error(generation: u64, is_rdp: bool, detail: impl Into<String>) -> Self {
        let mut evidence = vec![format!("probe_error:{}", detail.into())];
        if is_rdp {
            evidence.push("rdp_session:SM_REMOTESESSION=1".to_string());
        }
        Self {
            driver_kind: VddDriverKind::None,
            state: VddHealthState::Unknown,
            reason_code: VddReasonCode::ProbeError,
            evidence,
            active_monitor: None,
            is_rdp,
            capture_ready: false,
            checked_generation: generation,
            recommended_action: VddRecommendedAction::RetryProbe,
        }
    }

    /// Snapshot emitted when `prefer_virtual_display == false` (`--no-vdd`), short-circuiting
    /// background SetupAPI / registry driver probes for strict EDR environments.
    pub fn disabled_by_policy(generation: u64, is_rdp: bool) -> Self {
        Self {
            driver_kind: VddDriverKind::None,
            state: VddHealthState::Unknown,
            reason_code: VddReasonCode::NoDriverFound,
            evidence: vec!["vdd_probe_skipped:prefer_virtual_display=false".to_string()],
            active_monitor: None,
            is_rdp,
            capture_ready: false,
            checked_generation: generation,
            recommended_action: VddRecommendedAction::None,
        }
    }

    /// Returns `true` when the driver is confirmed installed or online-ready.
    pub fn is_healthy_or_ready(&self) -> bool {
        matches!(
            self.state,
            VddHealthState::Active | VddHealthState::Installed
        )
    }

    /// Returns `true` when automatic 0/2/5/10s bounded retries should stop immediately.
    pub fn should_stop_retry(&self) -> bool {
        matches!(
            self.state,
            VddHealthState::Active
                | VddHealthState::Installed
                | VddHealthState::NeedReboot
                | VddHealthState::AdminRequired
        ) || self
            .evidence
            .iter()
            .any(|e| e.starts_with("vdd_probe_skipped:"))
    }

    /// Official trusted download/guide URL for the current state.
    ///
    /// Defaults to VirtualDrivers' **MTT Virtual Display Driver** Releases page. Preserves the
    /// SudoVDA Releases link when SudoVDA is already installed/active so users are never forced
    /// to migrate.
    pub fn recommended_guide_url(&self) -> &'static str {
        if self.driver_kind == VddDriverKind::SudoVda
            && matches!(
                self.state,
                VddHealthState::Installed | VddHealthState::Active
            )
        {
            SUDOVDA_RELEASE_URL
        } else {
            VDD_GUIDE_URL
        }
    }
}

/// One PnP display device node observed via read-only SetupAPI / CfgMgr32 queries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VddDevnodeEvidence {
    pub driver_kind: VddDriverKind,
    pub needs_restart: bool,
    pub access_denied: bool,
    pub problem_code: Option<u32>,
    pub detail: String,
}

/// Raw read-only OS evidence fed into the pure [`evaluate_vdd_health`] state reducer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VddProbeEvidence {
    pub checked_generation: u64,
    pub is_rdp: bool,
    pub monitors: Vec<MonitorDescriptor>,
    /// Device names from `monitors` that passed `is_monitor_capture_ready`.
    pub capture_ready_devices: Vec<String>,
    /// Drivers detected via `EnumDisplayDevicesW` across all adapters (active or detached).
    pub adapter_drivers: Vec<(VddDriverKind, String)>,
    /// Present display-class PnP devnodes classified as known VDDs.
    pub devnodes: Vec<VddDevnodeEvidence>,
    /// Drivers found in `HKLM\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-...}`.
    pub registry_class_drivers: Vec<(VddDriverKind, String)>,
    /// Whether `HKLM\SOFTWARE\SudoMaker\SudoVDA` exists.
    pub sudovda_reg_key_present: bool,
    /// Concrete OS `ERROR_ACCESS_DENIED` observed while reading registry keys.
    pub registry_access_denied: bool,
    /// Concrete OS `ERROR_ACCESS_DENIED` / `CR_ACCESS_DENIED` observed while reading devnodes.
    pub devnode_access_denied: bool,
    /// Whether each read-only scan completed without OS/API failure.
    pub adapter_scan_ok: bool,
    pub registry_scan_ok: bool,
    pub devnode_scan_ok: bool,
    /// `PendingFileRenameOperations` entries that explicitly reference a known VDD driver binary.
    pub pending_reboot_files: Vec<String>,
    /// Timeout duration when the bounded worker did not finish in time.
    pub probe_timeout_ms: Option<u64>,
    /// Unexpected OS or thread error message.
    pub probe_error: Option<String>,
    /// `true` when running on a non-Windows platform where Win32 probing is unsupported.
    pub unsupported_platform: bool,
}

fn push_unique_evidence(out: &mut Vec<String>, item: String) {
    if !item.is_empty() && !out.iter().any(|existing| existing == &item) {
        out.push(item);
    }
}

fn classify_online_virtual_driver(m: &MonitorDescriptor) -> VddDriverKind {
    let kind = detect_driver_kind(&m.adapter_string, &m.device_name);
    if kind.is_available() {
        kind
    } else {
        VddDriverKind::GenericIdd
    }
}

fn is_device_in_capture_ready_list(device_name: &str, ready_list: &[String]) -> bool {
    ready_list
        .iter()
        .any(|d| d.eq_ignore_ascii_case(device_name.trim()))
}

fn append_coexisting_evidence(evidence: &mut Vec<String>, input: &VddProbeEvidence) {
    if input.is_rdp {
        push_unique_evidence(evidence, "rdp_session:SM_REMOTESESSION=1".to_string());
    }
    for (kind, detail) in &input.adapter_drivers {
        if kind.is_available() {
            push_unique_evidence(
                evidence,
                format!("adapter:{}:{detail}", kind.display_name()),
            );
        }
    }
    for dn in &input.devnodes {
        if dn.driver_kind.is_available() {
            if dn.needs_restart {
                push_unique_evidence(
                    evidence,
                    format!(
                        "devnode_need_restart:{}:{}",
                        dn.driver_kind.display_name(),
                        dn.detail
                    ),
                );
            } else if let Some(code) = dn.problem_code {
                push_unique_evidence(
                    evidence,
                    format!(
                        "devnode_problem:{code}:{}:{}",
                        dn.driver_kind.display_name(),
                        dn.detail
                    ),
                );
            } else {
                push_unique_evidence(
                    evidence,
                    format!("devnode:{}:{}", dn.driver_kind.display_name(), dn.detail),
                );
            }
        }
    }
    for (kind, detail) in &input.registry_class_drivers {
        if kind.is_available() {
            push_unique_evidence(
                evidence,
                format!("display_class:{}:{detail}", kind.display_name()),
            );
        }
    }
    if input.sudovda_reg_key_present {
        push_unique_evidence(
            evidence,
            format!("reg_sudovda:HKLM\\{SUDOVDA_REGISTRY_SUBKEY}"),
        );
    }
    for file in &input.pending_reboot_files {
        push_unique_evidence(evidence, format!("pending_file_rename:{file}"));
    }
}

/// Pure, deterministic reducer converting raw read-only OS evidence into a [`VddHealthSnapshot`].
///
/// Key invariants:
/// 1. Timeout, probe error, access denial, RDP-hidden topology, and registry residue are NEVER
///    misclassified as `missing` or `active`.
/// 2. `need-reboot` and `admin-required` require concrete OS evidence.
/// 3. When multiple drivers coexist, the actual online capture-ready virtual monitor wins over
///    any offline higher-priority driver.
/// 4. `active` strictly means the virtual monitor is online and passed geometry/`HMONITOR`
///    capture-readiness checks — never that a frame was captured or a session is bound to it.
pub fn evaluate_vdd_health(input: &VddProbeEvidence) -> VddHealthSnapshot {
    if let Some(timeout_ms) = input.probe_timeout_ms {
        return VddHealthSnapshot::probe_timeout(
            input.checked_generation,
            input.is_rdp,
            timeout_ms,
        );
    }
    if let Some(ref err) = input.probe_error {
        return VddHealthSnapshot::probe_error(input.checked_generation, input.is_rdp, err.clone());
    }
    if input.unsupported_platform {
        return VddHealthSnapshot {
            driver_kind: VddDriverKind::None,
            state: VddHealthState::Unknown,
            reason_code: VddReasonCode::ProbeUnsupportedPlatform,
            evidence: vec!["platform:non_windows".to_string()],
            active_monitor: None,
            is_rdp: input.is_rdp,
            capture_ready: false,
            checked_generation: input.checked_generation,
            recommended_action: VddRecommendedAction::None,
        };
    }

    let mut evidence = Vec::new();
    if input.is_rdp {
        push_unique_evidence(&mut evidence, "rdp_session:SM_REMOTESESSION=1".to_string());
    }

    // 1. Multi-driver priority: actual online virtual monitors always take precedence over offline
    //    drivers in adapters, devnodes, or registry.
    let virtual_monitors: Vec<(&MonitorDescriptor, VddDriverKind, bool)> = input
        .monitors
        .iter()
        .filter(|m| m.is_virtual)
        .map(|m| {
            let kind = classify_online_virtual_driver(m);
            let ready = m.width >= 360
                && m.height >= 360
                && is_device_in_capture_ready_list(&m.device_name, &input.capture_ready_devices);
            (m, kind, ready)
        })
        .collect();

    if let Some((mon, kind, _)) = virtual_monitors
        .iter()
        .filter(|(_, _, ready)| *ready)
        .max_by_key(|(_, kind, _)| kind.priority())
    {
        push_unique_evidence(
            &mut evidence,
            format!(
                "active_monitor:{}:{}:{}x{}:capture_ready",
                mon.device_name, mon.adapter_string, mon.width, mon.height
            ),
        );
        append_coexisting_evidence(&mut evidence, input);
        return VddHealthSnapshot {
            driver_kind: *kind,
            state: VddHealthState::Active,
            reason_code: VddReasonCode::VirtualMonitorReady,
            evidence,
            active_monitor: Some(mon.device_name.clone()),
            is_rdp: input.is_rdp,
            capture_ready: true,
            checked_generation: input.checked_generation,
            recommended_action: VddRecommendedAction::None,
        };
    }

    // 2. Concrete OS evidence of pending restart for a VDD driver (no online capture-ready VDD).
    let restart_devnode = input
        .devnodes
        .iter()
        .filter(|dn| dn.driver_kind.is_available() && dn.needs_restart)
        .max_by_key(|dn| dn.driver_kind.priority());
    if restart_devnode.is_some() || !input.pending_reboot_files.is_empty() {
        let driver_kind = restart_devnode
            .map(|dn| dn.driver_kind)
            .or_else(|| {
                input
                    .adapter_drivers
                    .iter()
                    .chain(input.registry_class_drivers.iter())
                    .map(|(k, _)| *k)
                    .max_by_key(|k| k.priority())
            })
            .or_else(|| {
                input
                    .sudovda_reg_key_present
                    .then_some(VddDriverKind::SudoVda)
            })
            .unwrap_or(VddDriverKind::None);
        append_coexisting_evidence(&mut evidence, input);
        return VddHealthSnapshot {
            driver_kind,
            state: VddHealthState::NeedReboot,
            reason_code: VddReasonCode::DevnodeNeedRestart,
            evidence,
            active_monitor: None,
            is_rdp: input.is_rdp,
            capture_ready: false,
            checked_generation: input.checked_generation,
            recommended_action: VddRecommendedAction::RebootWindows,
        };
    }

    // 3. Online virtual monitor exists, but failed geometry/HMONITOR capture-readiness checks.
    if let Some((mon, kind, _)) = virtual_monitors
        .iter()
        .max_by_key(|(_, kind, _)| kind.priority())
    {
        push_unique_evidence(
            &mut evidence,
            format!(
                "online_monitor_not_ready:{}:{}:{}x{}",
                mon.device_name, mon.adapter_string, mon.width, mon.height
            ),
        );
        append_coexisting_evidence(&mut evidence, input);
        return VddHealthSnapshot {
            driver_kind: *kind,
            state: VddHealthState::Installed,
            reason_code: VddReasonCode::VirtualMonitorNotReady,
            evidence,
            active_monitor: Some(mon.device_name.clone()),
            is_rdp: input.is_rdp,
            capture_ready: false,
            checked_generation: input.checked_generation,
            recommended_action: if input.is_rdp {
                VddRecommendedAction::DisconnectRdp
            } else {
                VddRecommendedAction::RetryProbe
            },
        };
    }

    // 4. Concrete OS permission denial (`ERROR_ACCESS_DENIED` / `CR_ACCESS_DENIED`).
    let denied_devnode = input.devnodes.iter().any(|dn| dn.access_denied);
    if input.registry_access_denied || input.devnode_access_denied || denied_devnode {
        if input.registry_access_denied {
            push_unique_evidence(
                &mut evidence,
                "reg_access_denied:ERROR_ACCESS_DENIED".to_string(),
            );
        }
        if input.devnode_access_denied || denied_devnode {
            push_unique_evidence(
                &mut evidence,
                "devnode_access_denied:CR_ACCESS_DENIED".to_string(),
            );
        }
        append_coexisting_evidence(&mut evidence, input);
        let driver_kind = input
            .adapter_drivers
            .iter()
            .map(|(k, _)| *k)
            .chain(input.devnodes.iter().map(|dn| dn.driver_kind))
            .chain(input.registry_class_drivers.iter().map(|(k, _)| *k))
            .filter(|k| k.is_available())
            .max_by_key(|k| k.priority())
            .unwrap_or(VddDriverKind::None);
        return VddHealthSnapshot {
            driver_kind,
            state: VddHealthState::AdminRequired,
            reason_code: VddReasonCode::AccessDenied,
            evidence,
            active_monitor: None,
            is_rdp: input.is_rdp,
            capture_ready: false,
            checked_generation: input.checked_generation,
            recommended_action: VddRecommendedAction::RequestAdminCheck,
        };
    }

    // 5. Healthy detached/inactive display adapter or healthy PnP devnode.
    let best_adapter_or_healthy_devnode = input
        .adapter_drivers
        .iter()
        .map(|(k, _)| *k)
        .chain(
            input
                .devnodes
                .iter()
                .filter(|dn| dn.problem_code.is_none() && !dn.needs_restart && !dn.access_denied)
                .map(|dn| dn.driver_kind),
        )
        .filter(|k| k.is_available())
        .max_by_key(|k| k.priority());

    if let Some(driver_kind) = best_adapter_or_healthy_devnode {
        append_coexisting_evidence(&mut evidence, input);
        let (reason_code, recommended_action) = if input.is_rdp {
            (
                VddReasonCode::DriverHiddenByRdp,
                VddRecommendedAction::DisconnectRdp,
            )
        } else {
            (
                VddReasonCode::DriverInstalledDetached,
                VddRecommendedAction::AttachOrConnect,
            )
        };
        return VddHealthSnapshot {
            driver_kind,
            state: VddHealthState::Installed,
            reason_code,
            evidence,
            active_monitor: None,
            is_rdp: input.is_rdp,
            capture_ready: false,
            checked_generation: input.checked_generation,
            recommended_action,
        };
    }

    // 6. Present PnP devnode reporting a non-restart problem (disabled, failed start, blocked, etc.).
    if let Some(problem_dn) = input
        .devnodes
        .iter()
        .filter(|dn| dn.driver_kind.is_available() && dn.problem_code.is_some())
        .max_by_key(|dn| dn.driver_kind.priority())
    {
        append_coexisting_evidence(&mut evidence, input);
        return VddHealthSnapshot {
            driver_kind: problem_dn.driver_kind,
            state: VddHealthState::Unknown,
            reason_code: VddReasonCode::DevnodeProblem,
            evidence,
            active_monitor: None,
            is_rdp: input.is_rdp,
            capture_ready: false,
            checked_generation: input.checked_generation,
            recommended_action: VddRecommendedAction::RequestAdminCheck,
        };
    }

    // 7. Display Class registry hit with no active monitor, adapter, or PnP devnode.
    //    Inside RDP, console adapters are hidden by Windows so Display Class confirms installation;
    //    outside RDP, registry-only entries represent leftover residue (never `active` or `missing`).
    let best_reg_class = input
        .registry_class_drivers
        .iter()
        .map(|(k, _)| *k)
        .filter(|k| k.is_available())
        .max_by_key(|k| k.priority());

    if input.is_rdp
        && let Some(driver_kind) = best_reg_class
    {
        append_coexisting_evidence(&mut evidence, input);
        return VddHealthSnapshot {
            driver_kind,
            state: VddHealthState::Installed,
            reason_code: VddReasonCode::DriverHiddenByRdp,
            evidence,
            active_monitor: None,
            is_rdp: true,
            capture_ready: false,
            checked_generation: input.checked_generation,
            recommended_action: VddRecommendedAction::DisconnectRdp,
        };
    }

    if let Some(driver_kind) = best_reg_class.or_else(|| {
        input
            .sudovda_reg_key_present
            .then_some(VddDriverKind::SudoVda)
    }) {
        append_coexisting_evidence(&mut evidence, input);
        push_unique_evidence(
            &mut evidence,
            format!("registry_residue:{}", driver_kind.display_name()),
        );
        return VddHealthSnapshot {
            driver_kind,
            state: VddHealthState::Unknown,
            reason_code: VddReasonCode::DriverRegistryResidue,
            evidence,
            active_monitor: None,
            is_rdp: input.is_rdp,
            capture_ready: false,
            checked_generation: input.checked_generation,
            recommended_action: VddRecommendedAction::InstallDriver,
        };
    }

    // 8. Incomplete read-only scan or RDP session hiding topology must NEVER report `missing`.
    if !input.adapter_scan_ok || !input.registry_scan_ok || !input.devnode_scan_ok {
        if !input.adapter_scan_ok {
            push_unique_evidence(&mut evidence, "scan_incomplete:adapters".to_string());
        }
        if !input.registry_scan_ok {
            push_unique_evidence(&mut evidence, "scan_incomplete:display_class".to_string());
        }
        if !input.devnode_scan_ok {
            push_unique_evidence(&mut evidence, "scan_incomplete:devnodes".to_string());
        }
        let (reason_code, recommended_action) = if input.is_rdp {
            (
                VddReasonCode::RdpHidesTopology,
                VddRecommendedAction::DisconnectRdp,
            )
        } else {
            (VddReasonCode::ProbeError, VddRecommendedAction::RetryProbe)
        };
        return VddHealthSnapshot {
            driver_kind: VddDriverKind::None,
            state: VddHealthState::Unknown,
            reason_code,
            evidence,
            active_monitor: None,
            is_rdp: input.is_rdp,
            capture_ready: false,
            checked_generation: input.checked_generation,
            recommended_action,
        };
    }

    // 9. Clean, complete scan with zero drivers, zero errors, zero residue.
    push_unique_evidence(&mut evidence, "scan_complete:no_vdd_found".to_string());
    VddHealthSnapshot {
        driver_kind: VddDriverKind::None,
        state: VddHealthState::Missing,
        reason_code: VddReasonCode::NoDriverFound,
        evidence,
        active_monitor: None,
        is_rdp: input.is_rdp,
        capture_ready: false,
        checked_generation: input.checked_generation,
        recommended_action: VddRecommendedAction::InstallDriver,
    }
}

/// Pure single-flight probe coordinator with monotonic generation fencing and stale-drop semantics.
#[derive(Clone, Debug, Default)]
pub struct VddProbeCoordinator {
    next_generation: u64,
    latest_applied_generation: u64,
    in_flight: bool,
    in_flight_generation: Option<u64>,
    snapshot: VddHealthSnapshot,
}

impl VddProbeCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a new probe generation, or returns `None` if one is already in flight (coalescing
    /// duplicate clicks/events).
    pub fn begin_probe(&mut self, is_rdp: bool) -> Option<u64> {
        if self.in_flight {
            return None;
        }
        self.next_generation = self.next_generation.saturating_add(1);
        let generation = self.next_generation;
        self.in_flight = true;
        self.in_flight_generation = Some(generation);
        self.snapshot = VddHealthSnapshot::checking(generation, is_rdp);
        Some(generation)
    }

    /// Applies a finished probe snapshot iff its generation is not stale.
    ///
    /// Returns `true` when the snapshot was accepted and `false` when dropped as stale.
    pub fn apply_result(&mut self, result: VddHealthSnapshot) -> bool {
        if result.checked_generation < self.latest_applied_generation {
            return false;
        }
        if self
            .in_flight_generation
            .is_some_and(|g| result.checked_generation < g)
        {
            return false;
        }
        if self.in_flight_generation == Some(result.checked_generation) {
            self.in_flight = false;
            self.in_flight_generation = None;
        }
        self.latest_applied_generation = result.checked_generation;
        self.snapshot = result;
        true
    }

    pub fn snapshot(&self) -> &VddHealthSnapshot {
        &self.snapshot
    }

    pub fn is_in_flight(&self) -> bool {
        self.in_flight
    }

    pub fn current_generation(&self) -> u64 {
        self.next_generation
    }

    pub fn latest_applied_generation(&self) -> u64 {
        self.latest_applied_generation
    }
}

/// Pure bounded retry scheduler implementing the 0/2/5/10s schedule (stopping immediately on success
/// or concrete actionable terminal state).
#[derive(Clone, Debug, Default)]
pub struct VddRetrySchedule {
    active: bool,
    next_step: usize,
}

impl VddRetrySchedule {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a retry sequence and returns `Some(0)` for the immediate probe, or `None` if a
    /// retry sequence is already active (coalescing duplicate triggers).
    pub fn start(&mut self) -> Option<u64> {
        if self.active {
            return None;
        }
        self.active = true;
        self.next_step = 1;
        VDD_RETRY_DELAYS_MS.first().copied()
    }

    /// Cancels any pending retries.
    pub fn cancel(&mut self) {
        self.active = false;
        self.next_step = 0;
    }

    /// Advances the schedule after a completed probe snapshot, returning the next delay in ms or
    /// `None` when retries stop (success, reboot/admin required, or exhausted).
    pub fn on_probe_finished(&mut self, snapshot: &VddHealthSnapshot) -> Option<u64> {
        if !self.active {
            return None;
        }
        if snapshot.should_stop_retry() {
            self.cancel();
            return None;
        }
        if let Some(&delay) = VDD_RETRY_DELAYS_MS.get(self.next_step) {
            self.next_step += 1;
            Some(delay)
        } else {
            self.cancel();
            None
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }
}

/// Filters `PendingFileRenameOperations` entries to those explicitly referencing a known VDD
/// driver package/binary so unrelated Windows updates never trigger false `need-reboot`.
pub fn filter_vdd_pending_rename_entries(entries: &[String]) -> Vec<String> {
    const MARKERS: &[&str] = &[
        "sudovda",
        "sudomaker",
        "mttvdd",
        "virtualdisplaydriver",
        "virtual-display-driver",
        "parsecvdd",
        "parsec virtual",
        "iddsampledriver",
    ];
    let mut matched = Vec::new();
    for entry in entries {
        let lower = entry.to_ascii_lowercase();
        if MARKERS.iter().any(|m| lower.contains(m)) {
            push_unique_evidence(&mut matched, entry.clone());
        }
    }
    matched
}

/// Parses a UTF-16 `REG_MULTI_SZ` buffer into non-empty strings.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_utf16_multi_sz(buf: &[u16]) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for (idx, &unit) in buf.iter().enumerate() {
        if unit == 0 {
            if idx == start {
                break;
            }
            let s = String::from_utf16_lossy(&buf[start..idx]);
            if !s.trim().is_empty() {
                out.push(s);
            }
            start = idx + 1;
        }
    }
    out
}

/// Collects a 100% read-only [`VddProbeEvidence`] snapshot from the local OS.
/// When `prefer_virtual_display == false`, short-circuits immediately with zero SetupAPI or
/// registry driver probes (safe for strict EDR machines).
pub fn collect_vdd_probe_evidence_if_enabled(
    checked_generation: u64,
    prefer_virtual_display: bool,
) -> Option<VddProbeEvidence> {
    if !prefer_virtual_display {
        return None;
    }
    Some(collect_vdd_probe_evidence(checked_generation))
}

/// Collects a 100% read-only [`VddProbeEvidence`] snapshot from the local OS.
pub fn collect_vdd_probe_evidence(checked_generation: u64) -> VddProbeEvidence {
    let is_rdp = is_rdp_session();
    #[cfg(windows)]
    {
        windows_impl::collect_vdd_probe_evidence_win32(checked_generation, is_rdp)
    }
    #[cfg(not(windows))]
    {
        VddProbeEvidence {
            checked_generation,
            is_rdp,
            unsupported_platform: true,
            ..Default::default()
        }
    }
}

/// Runs a single bounded read-only VDD health probe off the caller thread with explicit timeout
/// protection, or short-circuits immediately with zero SetupAPI / registry probes when
/// `prefer_virtual_display == false` (`--no-vdd`).
pub fn probe_vdd_health_bounded_with_preference(
    checked_generation: u64,
    timeout: std::time::Duration,
    prefer_virtual_display: bool,
) -> VddHealthSnapshot {
    if !prefer_virtual_display {
        return VddHealthSnapshot::disabled_by_policy(checked_generation, is_rdp_session());
    }
    probe_vdd_health_bounded(checked_generation, timeout)
}

/// Runs a single bounded read-only VDD health probe off the caller thread with explicit timeout
/// protection. Never modifies display topology, registry, or privilege level.
pub fn probe_vdd_health_bounded(
    checked_generation: u64,
    timeout: std::time::Duration,
) -> VddHealthSnapshot {
    let is_rdp = is_rdp_session();
    let (tx, rx) = std::sync::mpsc::channel();
    let spawn_res = std::thread::Builder::new()
        .name(format!("vela-vdd-probe-{checked_generation}"))
        .spawn(move || {
            let evidence = collect_vdd_probe_evidence(checked_generation);
            let snapshot = evaluate_vdd_health(&evidence);
            let _ = tx.send(snapshot);
        });
    if let Err(err) = spawn_res {
        return VddHealthSnapshot::probe_error(
            checked_generation,
            is_rdp,
            format!("spawn_failed:{err}"),
        );
    }
    match rx.recv_timeout(timeout) {
        Ok(snapshot) => snapshot,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            VddHealthSnapshot::probe_timeout(checked_generation, is_rdp, timeout.as_millis() as u64)
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            VddHealthSnapshot::probe_error(checked_generation, is_rdp, "worker_disconnected")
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

/// Fast check for whether `path` currently has at least one pending `DisplayLease`.
pub fn has_pending_display_leases_at(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    load_display_leases_from(path)
        .values()
        .any(|lease| lease.has_any_pending() || lease.status == DisplayLeaseStatus::PendingRetry)
}

/// Fast check for whether the active process lease file has any pending `DisplayLease` entries.
pub fn has_pending_display_leases() -> bool {
    let path = config::vdd_display_lease_path(crate::service::is_running_as_system());
    has_pending_display_leases_at(&path)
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

/// Recovers any orphaned or `PendingRetry` persisted `DisplayLease` entries on disk (skipping
/// `exclude_active_device`), deferring safely when the desktop is locked or isolated.
pub fn recover_orphaned_leases_excluding(
    exclude_active_device: Option<&str>,
) -> LeaseReclaimOutcome {
    let lease_path = config::vdd_display_lease_path(crate::service::is_running_as_system());
    let desktop_unavailable = crate::lock_screen::probe_lock_state().state.is_isolated();
    recover_orphaned_leases_at_ordered(
        &lease_path,
        exclude_active_device,
        desktop_unavailable,
        crate::service::is_process_alive,
        enumerate_monitors,
        |lease, live_monitors| {
            let Some(vdd_mon) = live_monitors
                .iter()
                .find(|m| m.is_virtual && m.device_name.eq_ignore_ascii_case(&lease.device_name))
            else {
                return true;
            };
            let dest_work = if vdd_mon.is_primary {
                // Only evacuate from a primary VDD when Vela temporarily promoted it and the
                // original physical primary monitor is still live as a safe evacuation target.
                if !lease.pending_primary_restore {
                    return true;
                }
                let Some(orig_primary) = lease
                    .original_primary_device
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return true;
                };
                let Some(orig_mon) = live_monitors
                    .iter()
                    .find(|m| !m.is_virtual && m.device_name.eq_ignore_ascii_case(orig_primary))
                else {
                    return true;
                };
                (
                    orig_mon.left,
                    orig_mon.top,
                    i32::from(orig_mon.width),
                    i32::from(orig_mon.height),
                )
            } else {
                let Some(primary_work) =
                    crate::display::primary_monitor_work_area().or_else(|| {
                        find_primary_monitor(live_monitors)
                            .map(|p| (p.left, p.top, i32::from(p.width), i32::from(p.height)))
                    })
                else {
                    return false;
                };
                primary_work
            };
            let vdd_bounds = (
                vdd_mon.left,
                vdd_mon.top,
                i32::from(vdd_mon.width),
                i32::from(vdd_mon.height),
            );
            let (_count, verified) =
                crate::windows_mgr::evacuate_windows_from_monitor_verified(vdd_bounds, dest_work);
            verified
        },
        |lease, orig_hdr_enabled| {
            #[cfg(windows)]
            {
                set_monitor_advanced_color_enabled_verified(&lease.device_name, orig_hdr_enabled)
            }
            #[cfg(not(windows))]
            {
                let _ = (lease, orig_hdr_enabled);
                true
            }
        },
        |lease, live_monitors| {
            #[cfg(windows)]
            {
                let Some(orig_primary) = lease
                    .original_primary_device
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return true;
                };
                let Some(targets) = plan_restore_original_primary(
                    live_monitors,
                    orig_primary,
                    &lease.original_monitor_positions,
                ) else {
                    return true;
                };
                if let Err(err) = windows_impl::apply_monitor_primary_layout_win32(&targets) {
                    warn!(
                        "Orphan DisplayLease '{}': failed to restore original primary '{}': {err:#}",
                        lease.device_name, orig_primary
                    );
                    return false;
                }
                poll_until_monitor_is_primary_interruptible(
                    orig_primary,
                    std::time::Duration::from_millis(600),
                    std::time::Duration::from_millis(30),
                    enumerate_monitors,
                    || false,
                )
                .is_some()
                    || !enumerate_monitors()
                        .iter()
                        .any(|m| m.device_name.eq_ignore_ascii_case(orig_primary))
            }
            #[cfg(not(windows))]
            {
                let _ = (lease, live_monitors);
                true
            }
        },
        |lease| {
            #[cfg(windows)]
            {
                let live = enumerate_monitors();
                if !can_safely_reclaim_lease_detach(lease, &live) {
                    return false;
                }
                let ok = match windows_impl::detach_virtual_display_ccd_win32(&lease.device_name) {
                    Ok(true) => true,
                    _ => windows_impl::detach_virtual_display_win32(&lease.device_name).is_ok(),
                };
                if !ok {
                    return false;
                }
                poll_until_virtual_monitor_detached(
                    &lease.device_name,
                    DETACH_SETTLE_MAX_WAIT,
                    std::time::Duration::from_millis(40),
                    enumerate_monitors,
                )
            }
            #[cfg(not(windows))]
            {
                let _ = lease;
                true
            }
        },
        |snap| {
            #[cfg(windows)]
            {
                if snap.width < 360 || snap.height < 360 {
                    return Err(-2);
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
                )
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
/// Detects the highest-priority installed VDD driver when `prefer_virtual_display == true`.
/// When `prefer_virtual_display == false` (`--no-vdd`), short-circuits immediately to
/// [`VddDriverKind::None`] with zero SetupAPI / registry / display adapter probing.
pub fn detect_installed_vdd_driver_if_enabled(prefer_virtual_display: bool) -> VddDriverKind {
    if !prefer_virtual_display {
        return VddDriverKind::None;
    }
    detect_installed_vdd_driver()
}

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

/// Default SDR content white level in nits when Windows CCD `GET_SDR_WHITE_LEVEL` is unavailable.
pub const DEFAULT_SDR_WHITE_NITS: f32 = crate::capture::gpu_yuv::DEFAULT_SDR_WHITE_NITS;

/// Decoded Windows CCD `DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO` capability & live HDR state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AdvancedColorInfo {
    pub supported: bool,
    pub enabled: bool,
    pub wide_color_enforced: bool,
    pub force_disabled: bool,
}

impl AdvancedColorInfo {
    /// Returns `true` when Windows permits enabling Advanced Color (HDR) on this target.
    pub const fn can_enable_hdr(self) -> bool {
        self.supported && !self.force_disabled
    }
}

/// Decodes the raw bitfield of `DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO.Anonymous.value`:
/// - bit 0: `advancedColorSupported`
/// - bit 1: `advancedColorEnabled`
/// - bit 2: `wideColorEnforced`
/// - bit 3: `advancedColorForceDisabled`
pub const fn decode_advanced_color_flags(flags: u32) -> AdvancedColorInfo {
    AdvancedColorInfo {
        supported: (flags & 0x01) != 0,
        enabled: (flags & 0x02) != 0,
        wide_color_enforced: (flags & 0x04) != 0,
        force_disabled: (flags & 0x08) != 0,
    }
}

/// Converts Windows CCD `DISPLAYCONFIG_SDR_WHITE_LEVEL.SDRWhiteLevel` (`1000` = `80 nits`,
/// `6000` = `480 nits`) to nits clamped to `[80.0, 480.0]`, defaulting to [`DEFAULT_SDR_WHITE_NITS`]
/// (`200.0`) when zero/unavailable.
pub fn decode_ccd_sdr_white_level_nits(raw_level: u32) -> f32 {
    if raw_level == 0 {
        return DEFAULT_SDR_WHITE_NITS;
    }
    ((raw_level as f32) * 80.0 / 1000.0).clamp(80.0, 480.0)
}

/// Policy action computed by [`evaluate_virtual_display_hdr_policy`] for Auto-HDR toggling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VirtualDisplayHdrAction {
    /// Persist `DisplayLease { pending_hdr_restore: true, original_hdr_enabled: Some(false) }`
    /// write-before-mutate, then enable Windows HDR and verify live end-state.
    EnableAndTrackRestore,
    /// Restore the virtual display's original HDR state (e.g. client switched to SDR or
    /// non-HDR client connected).
    RestoreOriginal(bool),
    /// Leave live Windows HDR state untouched.
    NoOp,
}

/// Pure-Rust policy engine for crash-safe Windows Virtual Display Auto-HDR toggling.
///
/// Hard invariants:
/// - **NEVER** auto-toggles physical monitors (`is_virtual_display == false` -> always `NoOp`).
/// - Enables HDR strictly when `client_supports_hdr_pq`, `requested_color_mode` is not `Sdr8Bit420`
///   or `Chroma444`, `supports_hdr`, and `!hdr_already_enabled`.
/// - Restores original HDR state whenever an active Vela HDR lease (`lease_pending_hdr_restore`)
///   is no longer wanted (e.g. user switches to `Sdr8Bit420`/`Chroma444` or an SDR client takes over).
pub fn evaluate_virtual_display_hdr_policy(
    is_virtual_display: bool,
    client_supports_hdr_pq: bool,
    requested_color_mode: crate::capture::VideoColorMode,
    supports_hdr: bool,
    hdr_already_enabled: bool,
    lease_pending_hdr_restore: bool,
    lease_original_hdr_enabled: Option<bool>,
) -> VirtualDisplayHdrAction {
    if !is_virtual_display {
        return VirtualDisplayHdrAction::NoOp;
    }
    let wants_auto_hdr = client_supports_hdr_pq
        && !matches!(
            requested_color_mode,
            crate::capture::VideoColorMode::Sdr8Bit420 | crate::capture::VideoColorMode::Chroma444
        );
    if wants_auto_hdr {
        if supports_hdr && !hdr_already_enabled {
            VirtualDisplayHdrAction::EnableAndTrackRestore
        } else {
            VirtualDisplayHdrAction::NoOp
        }
    } else if lease_pending_hdr_restore {
        VirtualDisplayHdrAction::RestoreOriginal(lease_original_hdr_enabled.unwrap_or(false))
    } else {
        VirtualDisplayHdrAction::NoOp
    }
}

/// Queries live Windows Advanced Color (HDR) capability and enabled state for `device_name`
/// via CCD `DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO`.
pub fn query_monitor_advanced_color_info(device_name: &str) -> Option<AdvancedColorInfo> {
    #[cfg(windows)]
    {
        windows_impl::get_advanced_color_info_win32(device_name)
    }
    #[cfg(not(windows))]
    {
        let _ = device_name;
        None
    }
}

/// Queries the live Windows SDR content white level (in nits, `80.0..=480.0`) for `device_name`
/// via CCD `DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL`, falling back cleanly to
/// [`DEFAULT_SDR_WHITE_NITS`] (`200.0`) when unavailable.
pub fn query_monitor_sdr_white_nits(device_name: &str) -> f32 {
    #[cfg(windows)]
    {
        windows_impl::get_sdr_white_level_nits_win32(device_name).unwrap_or(DEFAULT_SDR_WHITE_NITS)
    }
    #[cfg(not(windows))]
    {
        let _ = device_name;
        DEFAULT_SDR_WHITE_NITS
    }
}

/// Toggles Windows Advanced Color (HDR) on `device_name` via CCD
/// `DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE` and verifies the live end-state via
/// `DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO`.
pub fn set_monitor_advanced_color_enabled_verified(device_name: &str, enable: bool) -> bool {
    #[cfg(windows)]
    {
        windows_impl::set_advanced_color_state_verified_win32(device_name, enable)
    }
    #[cfg(not(windows))]
    {
        let _ = (device_name, enable);
        false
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

/// Plans promoting a non-primary virtual monitor (`target_device`) to Windows primary at `(0, 0)`
/// while shifting every other active monitor by `(-vx, -vy)` so exact relative multi-monitor
/// adjacency is preserved.
///
/// Guard rails:
/// - Requires at least 2 active monitors (`monitors.len() >= 2`).
/// - `target_device` must exist, be virtual (`is_virtual == true`), and NOT already be primary.
/// - A distinct current primary monitor must exist.
///
/// Returns `(original_primary_device, saved_original_positions, promoted_positions)`.
pub fn plan_promote_monitor_to_primary(
    monitors: &[MonitorDescriptor],
    target_device: &str,
) -> Option<(String, Vec<SavedMonitorPosition>, Vec<SavedMonitorPosition>)> {
    let needle = target_device.trim();
    if needle.is_empty() || monitors.len() < 2 {
        return None;
    }
    let target = monitors
        .iter()
        .find(|m| m.device_name.eq_ignore_ascii_case(needle))?;
    if !target.is_virtual || target.is_primary {
        return None;
    }
    let cur_primary = monitors
        .iter()
        .find(|m| m.is_primary && !m.device_name.eq_ignore_ascii_case(&target.device_name))?;
    let original_primary_device = cur_primary.device_name.clone();

    let saved_original_positions: Vec<SavedMonitorPosition> = monitors
        .iter()
        .map(|m| SavedMonitorPosition {
            device_name: m.device_name.clone(),
            pos_x: m.left,
            pos_y: m.top,
            is_primary: m.is_primary,
        })
        .collect();

    let (vx, vy) = (target.left, target.top);
    let mut promoted_positions = Vec::with_capacity(monitors.len());
    promoted_positions.push(SavedMonitorPosition {
        device_name: target.device_name.clone(),
        pos_x: 0,
        pos_y: 0,
        is_primary: true,
    });
    for m in monitors {
        if m.device_name.eq_ignore_ascii_case(&target.device_name) {
            continue;
        }
        promoted_positions.push(SavedMonitorPosition {
            device_name: m.device_name.clone(),
            pos_x: m.left.saturating_sub(vx),
            pos_y: m.top.saturating_sub(vy),
            is_primary: false,
        });
    }

    Some((
        original_primary_device,
        saved_original_positions,
        promoted_positions,
    ))
}

/// Plans restoring `original_primary_device` back to Windows primary at `(0, 0)` and restoring
/// every other still-active monitor in `live_monitors` to its saved pre-promotion `(pos_x, pos_y)`
/// (or cleanly shifted relative to `original_primary_device`'s current origin if a monitor was
/// newly attached while streaming).
///
/// Returns `None` if `original_primary_device` is empty or no longer present in `live_monitors`.
pub fn plan_restore_original_primary(
    live_monitors: &[MonitorDescriptor],
    original_primary_device: &str,
    saved_positions: &[SavedMonitorPosition],
) -> Option<Vec<SavedMonitorPosition>> {
    let needle = original_primary_device.trim();
    if needle.is_empty() {
        return None;
    }
    let orig_live = live_monitors
        .iter()
        .find(|m| m.device_name.eq_ignore_ascii_case(needle))?;
    let (ox, oy) = (orig_live.left, orig_live.top);
    let (saved_ox, saved_oy) = saved_positions
        .iter()
        .find(|s| s.device_name.eq_ignore_ascii_case(&orig_live.device_name))
        .map(|s| (s.pos_x, s.pos_y))
        .unwrap_or((0, 0));

    let mut targets = Vec::with_capacity(live_monitors.len());
    targets.push(SavedMonitorPosition {
        device_name: orig_live.device_name.clone(),
        pos_x: 0,
        pos_y: 0,
        is_primary: true,
    });
    for m in live_monitors {
        if m.device_name.eq_ignore_ascii_case(&orig_live.device_name) {
            continue;
        }
        let (pos_x, pos_y) = if let Some(saved) = saved_positions
            .iter()
            .find(|s| s.device_name.eq_ignore_ascii_case(&m.device_name))
        {
            (
                saved.pos_x.saturating_sub(saved_ox),
                saved.pos_y.saturating_sub(saved_oy),
            )
        } else {
            (m.left.saturating_sub(ox), m.top.saturating_sub(oy))
        };
        targets.push(SavedMonitorPosition {
            device_name: m.device_name.clone(),
            pos_x,
            pos_y,
            is_primary: false,
        });
    }
    Some(targets)
}

/// Polls `probe` in bounded intervals until `device_name` is reported as `is_primary == true`,
/// stopping immediately if `is_cancelled()` becomes `true`.
pub fn poll_until_monitor_is_primary_interruptible<F, FCancel>(
    device_name: &str,
    max_wait: std::time::Duration,
    poll_interval: std::time::Duration,
    mut probe: F,
    mut is_cancelled: FCancel,
) -> Option<MonitorDescriptor>
where
    F: FnMut() -> Vec<MonitorDescriptor>,
    FCancel: FnMut() -> bool,
{
    let needle = device_name.trim();
    if needle.is_empty() {
        return None;
    }
    let deadline = std::time::Instant::now() + max_wait;
    let step = poll_interval.max(std::time::Duration::from_millis(5));
    loop {
        if is_cancelled() {
            return None;
        }
        if let Some(m) = probe()
            .into_iter()
            .find(|m| m.device_name.eq_ignore_ascii_case(needle) && m.is_primary)
        {
            return Some(m);
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return None;
        }
        std::thread::sleep((deadline - now).min(step));
    }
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

/// Win32 `DEVMODEW::dmFields` bit constants mirrored in pure Rust so primary-promotion mode
/// preservation is unit-tested across all host platforms and statically checked against `windows`
/// SDK headers on Windows builds.
pub const WIN32_DM_POSITION: u32 = 0x0000_0020;
pub const WIN32_DM_DISPLAYORIENTATION: u32 = 0x0000_0080;
pub const WIN32_DM_BITSPERPEL: u32 = 0x0004_0000;
pub const WIN32_DM_PELSWIDTH: u32 = 0x0008_0000;
pub const WIN32_DM_PELSHEIGHT: u32 = 0x0010_0000;
pub const WIN32_DM_DISPLAYFREQUENCY: u32 = 0x0040_0000;

/// Computes the `DEVMODEW::dmFields` bitmask to stage during `CDS_UPDATEREGISTRY | CDS_NORESET`
/// primary-monitor promotion/restoration so Windows preserves each monitor's live resolution,
/// refresh rate, orientation, and color depth alongside `DM_POSITION` instead of reloading stale
/// registry modes (e.g. reverting an active `3840x2160@60Hz` VDD back to `1920x1080@120Hz`).
pub const fn preserved_primary_layout_dm_fields(
    current_dm_fields: u32,
    pels_width: u32,
    pels_height: u32,
    display_frequency: u32,
    display_orientation: u32,
    bits_per_pel: u32,
) -> u32 {
    let mut fields = WIN32_DM_POSITION;
    if pels_width > 0 && pels_height > 0 {
        fields |= WIN32_DM_PELSWIDTH | WIN32_DM_PELSHEIGHT;
        if display_orientation <= 3
            && ((current_dm_fields & WIN32_DM_DISPLAYORIENTATION) != 0 || display_orientation > 0)
        {
            fields |= WIN32_DM_DISPLAYORIENTATION;
        }
    }
    if display_frequency > 0 {
        fields |= WIN32_DM_DISPLAYFREQUENCY;
    }
    if bits_per_pel > 0 {
        fields |= WIN32_DM_BITSPERPEL;
    }
    fields
}

/// Returns `true` when post-commit `EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS)` read-back
/// confirms a monitor's active `(dmPelsWidth, dmPelsHeight, dmDisplayFrequency)` survived atomic
/// primary-layout commit without silently reverting to a stale registry mode.
pub const fn primary_layout_mode_survived(
    expected_width: u32,
    expected_height: u32,
    expected_hz: u32,
    actual_width: u32,
    actual_height: u32,
    actual_hz: u32,
) -> bool {
    if expected_width == 0 || expected_height == 0 {
        return true;
    }
    let hz_matches = expected_hz == 0 || actual_hz == expected_hz;
    actual_width == expected_width && actual_height == expected_height && hz_matches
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
/// AND passes `is_ready`, stopping immediately if `is_cancelled()` becomes `true`.
pub fn poll_until_virtual_monitor_ready_interruptible<FProbe, FReady, FCancel>(
    max_wait: std::time::Duration,
    poll_interval: std::time::Duration,
    mut probe: FProbe,
    mut is_ready: FReady,
    mut is_cancelled: FCancel,
) -> Option<MonitorDescriptor>
where
    FProbe: FnMut() -> Vec<MonitorDescriptor>,
    FReady: FnMut(&str) -> bool,
    FCancel: FnMut() -> bool,
{
    let deadline = std::time::Instant::now() + max_wait;
    let step = poll_interval.max(std::time::Duration::from_millis(5));
    loop {
        if is_cancelled() {
            return None;
        }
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
/// AND passes the caller's live capture-readiness check (`is_ready`).
pub fn poll_until_virtual_monitor_ready_with_check<FProbe, FReady>(
    max_wait: std::time::Duration,
    poll_interval: std::time::Duration,
    probe: FProbe,
    is_ready: FReady,
) -> Option<MonitorDescriptor>
where
    FProbe: FnMut() -> Vec<MonitorDescriptor>,
    FReady: FnMut(&str) -> bool,
{
    poll_until_virtual_monitor_ready_interruptible(max_wait, poll_interval, probe, is_ready, || {
        false
    })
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

/// Interruptible variant of [`poll_until_virtual_monitor_detached`] checking `is_cancelled()`
/// before each sleep slice so superseding operations exit early.
pub fn poll_until_virtual_monitor_detached_interruptible<F, FCancel>(
    device_name: &str,
    max_wait: std::time::Duration,
    poll_interval: std::time::Duration,
    mut probe: F,
    mut is_cancelled: FCancel,
) -> bool
where
    F: FnMut() -> Vec<MonitorDescriptor>,
    FCancel: FnMut() -> bool,
{
    let needle = device_name.trim();
    if needle.is_empty() {
        return true;
    }
    let deadline = std::time::Instant::now() + max_wait;
    let step = poll_interval.max(std::time::Duration::from_millis(5));
    loop {
        if is_cancelled() {
            return false;
        }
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

/// Polls `probe` in bounded intervals until `device_name` is no longer present in active monitor
/// enumeration, confirming Windows CCD/DWM actually finished detaching the virtual output.
pub fn poll_until_virtual_monitor_detached<F>(
    device_name: &str,
    max_wait: std::time::Duration,
    poll_interval: std::time::Duration,
    probe: F,
) -> bool
where
    F: FnMut() -> Vec<MonitorDescriptor>,
{
    poll_until_virtual_monitor_detached_interruptible(
        device_name,
        max_wait,
        poll_interval,
        probe,
        || false,
    )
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

/// Interruptible variant of [`poll_until_monitor_matches_mode`] checking `is_cancelled()` before
/// each sleep slice so superseding operations exit promptly without holding `op_lock`.
pub fn poll_until_monitor_matches_mode_interruptible<F, FCancel>(
    device_name: &str,
    expected_w: u16,
    expected_h: u16,
    max_wait: std::time::Duration,
    poll_interval: std::time::Duration,
    mut probe: F,
    mut is_cancelled: FCancel,
) -> Option<MonitorDescriptor>
where
    F: FnMut() -> Vec<MonitorDescriptor>,
    FCancel: FnMut() -> bool,
{
    let deadline = std::time::Instant::now() + max_wait;
    let step = poll_interval.max(std::time::Duration::from_millis(5));
    let mut latest = None;
    loop {
        if is_cancelled() {
            return latest;
        }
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

/// Polls `probe` briefly after `ChangeDisplaySettingsExW` until `device_name` reflects the newly
/// applied `(expected_w, expected_h)`, returning the latest observed descriptor if still settling.
pub fn poll_until_monitor_matches_mode<F>(
    device_name: &str,
    expected_w: u16,
    expected_h: u16,
    max_wait: std::time::Duration,
    poll_interval: std::time::Duration,
    probe: F,
) -> Option<MonitorDescriptor>
where
    F: FnMut() -> Vec<MonitorDescriptor>,
{
    poll_until_monitor_matches_mode_interruptible(
        device_name,
        expected_w,
        expected_h,
        max_wait,
        poll_interval,
        probe,
        || false,
    )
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
    /// True strictly when Vela attached/re-attached `detach_candidate_device` (never true for a
    /// user's pre-existing virtual display).
    detach_candidate_created_by_vela: bool,
    /// Active persistent `DisplayLease` held by this manager (if any).
    active_lease: Option<DisplayLease>,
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
/// Uses `op_lock` strictly around short Win32 display/DPI/snapshot mutations (NEVER held across
/// multi-hundred-ms `poll_until_*` sleep waits!) paired with `op_in_flight` + monotonic
/// `op_generation` fencing so concurrent `WM_DISPLAYCHANGE`, `recover_orphaned_leases`, and
/// non-blocking `try_*` queries fail-fast cleanly without freezing OS threads while superseding
/// disconnects abort stale polls immediately.
pub struct VirtualDisplayManager {
    allow_physical_resize: bool,
    op_lock: Mutex<()>,
    op_in_flight: AtomicUsize,
    op_generation: AtomicU64,
    auto_detach_virtual_display: AtomicBool,
    virtual_display_as_primary: AtomicBool,
    lease_generation: AtomicU64,
    state: Mutex<ManagerState>,
    recovery_in_progress: AtomicBool,
}

/// Refcounted RAII scope tracking active multi-step VDD transitions across unlocked
/// `poll_until_*` waits so an aborted/superseded thread exiting early NEVER clears `op_in_flight`
/// while a superseding thread is still mid-poll.
struct VddOpInFlightGuard<'a>(&'a AtomicUsize);
impl<'a> VddOpInFlightGuard<'a> {
    fn enter(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self(counter)
    }
}
impl Drop for VddOpInFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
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
            op_in_flight: AtomicUsize::new(0),
            op_generation: AtomicU64::new(0),
            auto_detach_virtual_display: AtomicBool::new(true),
            virtual_display_as_primary: AtomicBool::new(false),
            lease_generation: AtomicU64::new(1),
            state: Mutex::new(ManagerState::default()),
            recovery_in_progress: AtomicBool::new(false),
        }
    }

    /// Returns `true` when one or more display attach/mode/detach transitions are currently in
    /// flight (including during unlocked `poll_until_*` settle waits).
    pub fn is_operation_in_flight(&self) -> bool {
        self.op_in_flight.load(Ordering::Acquire) > 0 || self.op_lock.try_lock().is_err()
    }

    fn begin_op_generation(&self) -> u64 {
        self.op_generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Runs `poll_fn` with `op_lock` released (so concurrent disconnect/try_lock callers never
    /// freeze across multi-hundred-ms sleeps!) while keeping `op_in_flight` asserted, then
    /// re-acquires `op_lock` before returning.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn with_unlocked_poll<'a, T, F>(
        &'a self,
        op_guard: std::sync::MutexGuard<'a, ()>,
        poll_fn: F,
    ) -> (std::sync::MutexGuard<'a, ()>, T)
    where
        F: FnOnce() -> T,
    {
        drop(op_guard);
        let res = poll_fn();
        let next_guard = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        (next_guard, res)
    }

    /// Starts a new session lease generation (used for hot-reconnect handover so a superseding
    /// session adopts the warm VDD and prevents the old session's teardown from detaching it).
    pub fn begin_session_lease_generation(&self) -> u64 {
        let next_gen = self.lease_generation.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut guard) = self.state.lock()
            && let Some(ref mut lease) = guard.active_lease
        {
            lease.generation = next_gen;
            lease.status = DisplayLeaseStatus::Active;
            lease.updated_unix_ms = config::current_unix_ms();
            let lease_path = config::vdd_display_lease_path(crate::service::is_running_as_system());
            let _ = upsert_display_lease_at(&lease_path, lease);
        }
        next_gen
    }

    /// Returns the current monotonic session lease generation.
    pub fn current_lease_generation(&self) -> u64 {
        self.lease_generation.load(Ordering::Acquire)
    }

    /// Returns the virtual display Win32 device name explicitly owned by this manager's active
    /// session/lease (`None` when no virtual display is owned by this session).
    pub fn owned_virtual_device_name(&self) -> Option<String> {
        let guard = self.state.lock().ok()?;
        if guard.active_is_virtual
            && let Some(ref dev) = guard.active_device
            && !dev.trim().is_empty()
        {
            return Some(dev.clone());
        }
        if let Some(ref dev) = guard.detach_candidate_device
            && !dev.trim().is_empty()
        {
            return Some(dev.clone());
        }
        guard
            .active_lease
            .as_ref()
            .filter(|l| !l.device_name.trim().is_empty())
            .map(|l| l.device_name.clone())
    }

    /// Returns a clone of the currently active persistent [`DisplayLease`], if any.
    pub fn active_lease(&self) -> Option<DisplayLease> {
        self.state.lock().ok().and_then(|g| g.active_lease.clone())
    }

    /// Reconciles Windows Virtual Display Auto-HDR state for the currently active virtual display
    /// using write-before-mutate `DisplayLease` persistence and live CCD end-state verification.
    ///
    /// Returns `true` strictly when the virtual display's live HDR state actually changed.
    /// Never toggles physical monitors.
    pub fn reconcile_virtual_display_hdr(
        &self,
        client_supports_hdr_pq: bool,
        requested_color_mode: crate::capture::VideoColorMode,
    ) -> bool {
        let lease_path = config::vdd_display_lease_path(crate::service::is_running_as_system());
        self.reconcile_virtual_display_hdr_at_with_ops(
            &lease_path,
            client_supports_hdr_pq,
            requested_color_mode,
            query_monitor_advanced_color_info,
            set_monitor_advanced_color_enabled_verified,
        )
    }

    /// Testable core for [`Self::reconcile_virtual_display_hdr`] accepting injected CCD query/set
    /// hooks and an explicit `lease_path`.
    pub fn reconcile_virtual_display_hdr_at_with_ops<FQuery, FSet>(
        &self,
        lease_path: &Path,
        client_supports_hdr_pq: bool,
        requested_color_mode: crate::capture::VideoColorMode,
        mut query_hdr: FQuery,
        mut set_hdr_verified: FSet,
    ) -> bool
    where
        FQuery: FnMut(&str) -> Option<AdvancedColorInfo>,
        FSet: FnMut(&str, bool) -> bool,
    {
        let _op_guard = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (dev_name, is_virtual, lease_opt) = {
            let Ok(guard) = self.state.lock() else {
                return false;
            };
            if guard.simulated_only || !guard.active_is_virtual {
                return false;
            }
            let Some(dev) = guard.active_device.clone() else {
                return false;
            };
            (dev, guard.active_is_virtual, guard.active_lease.clone())
        };

        let Some(info) = query_hdr(&dev_name) else {
            return false;
        };
        let lease_pending = lease_opt.as_ref().is_some_and(|l| l.pending_hdr_restore);
        let lease_orig = lease_opt.as_ref().and_then(|l| l.original_hdr_enabled);

        let action = evaluate_virtual_display_hdr_policy(
            is_virtual,
            client_supports_hdr_pq,
            requested_color_mode,
            info.can_enable_hdr(),
            info.enabled,
            lease_pending,
            lease_orig,
        );

        match action {
            VirtualDisplayHdrAction::NoOp => false,
            VirtualDisplayHdrAction::EnableAndTrackRestore => {
                // Write-before-mutate: persist `pending_hdr_restore=true, original_hdr_enabled=Some(false)`
                // atomically BEFORE calling Win32 CCD `SET_ADVANCED_COLOR_STATE`.
                let mut updated_lease = lease_opt.unwrap_or_else(|| DisplayLease {
                    lease_id: format!(
                        "vela-lease-{}-{}",
                        std::process::id(),
                        self.lease_generation.load(Ordering::Acquire)
                    ),
                    generation: self.lease_generation.load(Ordering::Acquire),
                    owner_pid: std::process::id(),
                    wts_session_id: crate::service::current_windows_session_id(),
                    stable_device_id: crate::display::stable_device_id_for_device(&dev_name)
                        .unwrap_or_default(),
                    device_name: dev_name.clone(),
                    created_by_vela: false,
                    auto_detach_allowed: false,
                    pre_existing_virtual_devices: Vec::new(),
                    original_snapshot: None,
                    original_primary_device: None,
                    original_monitor_positions: Vec::new(),
                    pending_primary_restore: false,
                    pending_hdr_restore: false,
                    original_hdr_enabled: None,
                    status: DisplayLeaseStatus::Active,
                    pending_window_evacuation: true,
                    pending_mode_restore: false,
                    pending_dpi_restore: false,
                    pending_detach: false,
                    updated_unix_ms: config::current_unix_ms(),
                });
                updated_lease.pending_hdr_restore = true;
                updated_lease.original_hdr_enabled = Some(false);
                updated_lease.updated_unix_ms = config::current_unix_ms();
                if let Err(err) = upsert_display_lease_at(lease_path, &updated_lease) {
                    warn!(
                        "DisplayLease '{}': failed to persist pending_hdr_restore before enabling HDR: {err:#}; skipping Auto-HDR toggle",
                        dev_name
                    );
                    return false;
                }
                if let Ok(mut guard) = self.state.lock() {
                    guard.active_lease = Some(updated_lease.clone());
                }

                if set_hdr_verified(&dev_name, true) {
                    info!(
                        "Auto-enabled Windows HDR on virtual display '{}' for HDR10 client (original_hdr_enabled=false tracked in DisplayLease)",
                        dev_name
                    );
                    true
                } else {
                    warn!(
                        "Failed/unverified enabling Windows HDR on virtual display '{}'; checking live state to clean lease",
                        dev_name
                    );
                    let still_sdr = query_hdr(&dev_name).is_some_and(|live| !live.enabled);
                    if still_sdr {
                        updated_lease.pending_hdr_restore = false;
                        updated_lease.original_hdr_enabled = None;
                        updated_lease.updated_unix_ms = config::current_unix_ms();
                        if updated_lease.has_any_pending() {
                            let _ = upsert_display_lease_at(lease_path, &updated_lease);
                        } else {
                            remove_display_lease_at(lease_path, &updated_lease.store_key());
                        }
                        if let Ok(mut guard) = self.state.lock() {
                            guard.active_lease = Some(updated_lease);
                        }
                    }
                    false
                }
            }
            VirtualDisplayHdrAction::RestoreOriginal(orig_enabled) => {
                if set_hdr_verified(&dev_name, orig_enabled) {
                    info!(
                        "Restored Windows HDR state on virtual display '{}' to enabled={} (SDR/non-HDR client switch)",
                        dev_name, orig_enabled
                    );
                    if let Some(mut lease) = lease_opt {
                        lease.pending_hdr_restore = false;
                        lease.original_hdr_enabled = None;
                        lease.updated_unix_ms = config::current_unix_ms();
                        if lease.has_any_pending() {
                            let _ = upsert_display_lease_at(lease_path, &lease);
                        } else {
                            remove_display_lease_at(lease_path, &lease.store_key());
                        }
                        if let Ok(mut guard) = self.state.lock() {
                            guard.active_lease = Some(lease);
                        }
                    }
                    true
                } else {
                    warn!(
                        "Failed/unverified restoring Windows HDR state on virtual display '{}' to enabled={}; retaining pending_hdr_restore in DisplayLease",
                        dev_name, orig_enabled
                    );
                    false
                }
            }
        }
    }

    /// Generation-fenced disconnect reclaim: if a hot-reconnecting session already bumped
    /// `lease_generation`, returns `false` immediately without touching the handed-over VDD.
    pub fn restore_and_release_for_generation(
        &self,
        expected_gen: u64,
        allow_detach: bool,
    ) -> bool {
        if self.lease_generation.load(Ordering::Acquire) != expected_gen {
            info!(
                "Skipping VDD reclaim for stale lease generation {expected_gen} (current={}); handed over cleanly to hot reconnect",
                self.lease_generation.load(Ordering::Acquire)
            );
            return false;
        }
        self.restore_and_release_with_detach(allow_detach)
    }

    /// Recovers any orphaned or `PendingRetry` `DisplayLease` entries on disk (skips live active
    /// devices and defers cleanly when a VDD transition is in flight or the desktop is locked).
    pub fn recover_orphaned_leases(&self) -> LeaseReclaimOutcome {
        if self.op_in_flight.load(Ordering::Acquire) > 0 {
            return LeaseReclaimOutcome::Deferred;
        }
        let Ok(_op_guard) = self.op_lock.try_lock() else {
            return LeaseReclaimOutcome::Deferred;
        };
        if self.op_in_flight.load(Ordering::Acquire) > 0 {
            return LeaseReclaimOutcome::Deferred;
        }
        let exclude = self.active_device_name();
        recover_orphaned_leases_excluding(exclude.as_deref())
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

    /// Configures whether the virtual display should be temporarily promoted to Windows primary
    /// monitor during active streaming sessions (opt-in, defaults to `false`).
    pub fn set_virtual_display_as_primary(&self, enabled: bool) {
        self.virtual_display_as_primary
            .store(enabled, Ordering::Relaxed);
    }

    /// Returns whether temporary virtual display primary promotion is enabled.
    pub fn virtual_display_as_primary(&self) -> bool {
        self.virtual_display_as_primary.load(Ordering::Relaxed)
    }

    /// Returns the original Windows physical primary monitor device name saved when Vela
    /// temporarily promoted the virtual display to primary during the active session.
    pub fn original_primary_device_name(&self) -> Option<String> {
        self.state.lock().ok().and_then(|g| {
            g.active_lease
                .as_ref()
                .filter(|l| l.pending_primary_restore)
                .and_then(|l| l.original_primary_device.clone())
        })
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
    /// Releases `op_lock` across multi-hundred-ms `poll_until_*` sleep waits while keeping
    /// `op_in_flight` asserted so concurrent `WM_DISPLAYCHANGE`/recovery queries fail-fast cleanly.
    pub fn ensure_display(&self, spec: VirtualDisplaySpec) -> VirtualDisplayResult {
        let op_guard = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        let my_gen = self.begin_op_generation();
        let _in_flight_guard = VddOpInFlightGuard::enter(&self.op_in_flight);
        self.ensure_display_locked(op_guard, my_gen, spec.normalized())
    }

    /// Non-blocking variant of [`Self::ensure_display`]: fails fast (`None`) when another display
    /// transition is already in flight instead of freezing the caller OS thread.
    pub fn try_ensure_display(&self, spec: VirtualDisplaySpec) -> Option<VirtualDisplayResult> {
        if self.op_in_flight.load(Ordering::Acquire) > 0 {
            return None;
        }
        let Ok(op_guard) = self.op_lock.try_lock() else {
            return None;
        };
        if self.op_in_flight.load(Ordering::Acquire) > 0 {
            return None;
        }
        let my_gen = self.begin_op_generation();
        let _in_flight_guard = VddOpInFlightGuard::enter(&self.op_in_flight);
        Some(self.ensure_display_locked(op_guard, my_gen, spec.normalized()))
    }

    fn ensure_display_locked<'a>(
        &'a self,
        op_guard: std::sync::MutexGuard<'a, ()>,
        my_gen: u64,
        norm: VirtualDisplaySpec,
    ) -> VirtualDisplayResult {
        #[cfg(windows)]
        {
            self.ensure_display_win32_locked(op_guard, my_gen, norm)
        }
        #[cfg(not(windows))]
        {
            let _ = (op_guard, my_gen);
            let monitors = enumerate_monitors();
            self.ensure_display_simulated_locked(norm, &monitors, &[], || {})
        }
    }

    /// Updates the placement (`Corner`, `Right`, `Left`) of an already active managed display.
    pub fn set_placement(&self, placement: DisplayPlacement) -> Option<VirtualDisplayResult> {
        let op_guard = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        let next_spec = {
            let guard = self.state.lock().ok()?;
            let mut spec = guard.active_spec?;
            spec.placement = placement;
            spec
        };
        let my_gen = self.begin_op_generation();
        let _in_flight_guard = VddOpInFlightGuard::enter(&self.op_in_flight);
        Some(self.ensure_display_locked(op_guard, my_gen, next_spec.normalized()))
    }

    /// Non-blocking variant of [`Self::set_placement`]: returns `None` immediately when a display
    /// operation is already in flight.
    pub fn try_set_placement(&self, placement: DisplayPlacement) -> Option<VirtualDisplayResult> {
        if self.op_in_flight.load(Ordering::Acquire) > 0 {
            return None;
        }
        let Ok(op_guard) = self.op_lock.try_lock() else {
            return None;
        };
        if self.op_in_flight.load(Ordering::Acquire) > 0 {
            return None;
        }
        let next_spec = {
            let guard = self.state.lock().ok()?;
            let mut spec = guard.active_spec?;
            spec.placement = placement;
            spec
        };
        let my_gen = self.begin_op_generation();
        let _in_flight_guard = VddOpInFlightGuard::enter(&self.op_in_flight);
        Some(self.ensure_display_locked(op_guard, my_gen, next_spec.normalized()))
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
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut op_guard = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        let my_gen = self.begin_op_generation();
        let _in_flight_guard = VddOpInFlightGuard::enter(&self.op_in_flight);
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
        let detach_candidate_created_by_vela = guard.detach_candidate_created_by_vela;
        let detach_candidate = if allow_detach && detach_candidate_created_by_vela {
            guard.detach_candidate_device.take()
        } else {
            if allow_detach {
                guard.detach_candidate_device = None;
            }
            None
        };
        let mut active_lease = guard.active_lease.take();
        #[cfg(windows)]
        let mut saved_devmodes = std::mem::take(&mut guard.original_devmodes);

        guard.active_device = None;
        guard.active_spec = None;
        guard.active_driver = VddDriverKind::None;
        guard.active_is_virtual = false;
        guard.simulated_only = false;
        if allow_detach {
            guard.detach_candidate_created_by_vela = false;
        }
        drop(guard);

        let lease_path = config::vdd_display_lease_path(crate::service::is_running_as_system());

        // Step 1.25 (STRICTLY BEFORE primary restore, detach, and mode/DPI restore): restore
        // original Windows Advanced Color (HDR) state if Vela auto-enabled HDR on this virtual
        // display during the session.
        if let Some(ref mut lease) = active_lease
            && lease.pending_hdr_restore
        {
            #[cfg(windows)]
            if !simulated {
                let target_live = enumerate_monitors()
                    .iter()
                    .any(|m| m.device_name.eq_ignore_ascii_case(&lease.device_name));
                let restored = if !target_live {
                    true
                } else if let Some(orig_hdr) = lease.original_hdr_enabled {
                    set_monitor_advanced_color_enabled_verified(&lease.device_name, orig_hdr)
                } else {
                    true
                };
                if restored {
                    lease.pending_hdr_restore = false;
                    lease.original_hdr_enabled = None;
                    lease.updated_unix_ms = config::current_unix_ms();
                    let _ = upsert_display_lease_at(&lease_path, lease);
                } else {
                    lease.status = DisplayLeaseStatus::PendingRetry;
                    lease.updated_unix_ms = config::current_unix_ms();
                    let _ = upsert_display_lease_at(&lease_path, lease);
                    if let Ok(mut g) = self.state.lock() {
                        for (k, v) in &snapshots {
                            g.snapshots.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                        for (k, dm) in saved_devmodes {
                            g.original_devmodes.entry(k).or_insert(dm);
                        }
                        if let Some(dev) = detach_candidate {
                            g.detach_candidate_device = Some(dev);
                            g.detach_candidate_created_by_vela = detach_candidate_created_by_vela;
                        }
                        g.active_lease = Some(lease.clone());
                    }
                    warn!(
                        "DisplayLease '{}': HDR state restore deferred; refusing to restore primary or detach while VDD HDR state is unverified",
                        lease.device_name
                    );
                    return if snapshots.is_empty() {
                        None
                    } else {
                        Some(SnapshotRestoreStatus::Failed)
                    };
                }
            }
            #[cfg(not(windows))]
            {
                let _ = simulated;
                lease.pending_hdr_restore = false;
                lease.original_hdr_enabled = None;
            }
        }

        // Step 1.5 (STRICTLY BEFORE detach and mode/DPI restore): restore original Windows primary
        // monitor if Vela temporarily promoted the virtual display during this session.
        if let Some(ref mut lease) = active_lease
            && lease.pending_primary_restore
        {
            #[cfg(windows)]
            if !simulated {
                let (next_guard, restored) =
                    self.try_restore_original_primary_win32(op_guard, my_gen, lease);
                op_guard = next_guard;
                if !restored {
                    lease.status = DisplayLeaseStatus::PendingRetry;
                    lease.updated_unix_ms = config::current_unix_ms();
                    let _ = upsert_display_lease_at(&lease_path, lease);
                    if let Ok(mut g) = self.state.lock() {
                        for (k, v) in &snapshots {
                            g.snapshots.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                        for (k, dm) in saved_devmodes {
                            g.original_devmodes.entry(k).or_insert(dm);
                        }
                        if let Some(dev) = detach_candidate {
                            g.detach_candidate_device = Some(dev);
                            g.detach_candidate_created_by_vela = detach_candidate_created_by_vela;
                        }
                        g.active_lease = Some(lease.clone());
                    }
                    warn!(
                        "DisplayLease '{}': primary monitor restore deferred; refusing to detach or reset mode while VDD may still be primary",
                        lease.device_name
                    );
                    return if snapshots.is_empty() {
                        None
                    } else {
                        Some(SnapshotRestoreStatus::Failed)
                    };
                }
            }
            #[cfg(not(windows))]
            {
                let _ = simulated;
                lease.pending_primary_restore = false;
                lease.original_primary_device = None;
                lease.original_monitor_positions.clear();
            }
        }

        if snapshots.is_empty() {
            #[cfg(windows)]
            if !simulated
                && allow_detach
                && self.auto_detach_virtual_display()
                && let Some(ref dev_name) = detach_candidate
            {
                let (_op_guard, detached) = self.try_auto_detach_win32(op_guard, my_gen, dev_name);
                if detached {
                    remove_display_lease_at(&lease_path, dev_name);
                } else if let Some(mut lease) = active_lease {
                    lease.status = DisplayLeaseStatus::PendingRetry;
                    lease.pending_detach = true;
                    lease.updated_unix_ms = config::current_unix_ms();
                    let _ = upsert_display_lease_at(&lease_path, &lease);
                }
            } else if let Some(mut lease) = active_lease {
                if !allow_detach {
                    // Mid-session switch / handover: keep lease active in memory and sync cleared
                    // primary-restore flag to disk if still pending anything.
                    lease.updated_unix_ms = config::current_unix_ms();
                    let _ = upsert_display_lease_at(&lease_path, &lease);
                    if let Ok(mut g) = self.state.lock() {
                        g.active_lease = Some(lease);
                    }
                } else {
                    remove_display_lease_at(&lease_path, &lease.store_key());
                }
            }
            #[cfg(not(windows))]
            let _ = (detach_candidate, active_lease, &lease_path);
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
        {
            let (next_guard, detached) = self.try_auto_detach_win32(op_guard, my_gen, dev_name);
            op_guard = next_guard;
            detached.then(|| normalize_device_key(dev_name))
        } else {
            None
        };
        let _ = (&op_guard, my_gen);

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
            for (k, v) in &remaining_snaps {
                guard
                    .snapshots
                    .entry(k.clone())
                    .or_insert_with(|| v.clone());
            }
            #[cfg(windows)]
            for (k, dm) in remaining_devmodes {
                guard.original_devmodes.entry(k).or_insert(dm);
            }
        }

        if let Some(mut lease) = active_lease {
            if !has_remaining {
                remove_display_lease_at(&lease_path, &lease.store_key());
            } else {
                lease.status = DisplayLeaseStatus::PendingRetry;
                lease.updated_unix_ms = config::current_unix_ms();
                if let Some(rem) = remaining_snaps.get(&normalize_device_key(&lease.device_name)) {
                    lease.pending_mode_restore = rem.needs_mode_restore();
                    lease.pending_dpi_restore = rem.needs_dpi_restore();
                    lease.original_snapshot = Some(rem.clone());
                }
                let _ = upsert_display_lease_at(&lease_path, &lease);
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
    fn try_restore_original_primary_win32<'a>(
        &'a self,
        op_guard: std::sync::MutexGuard<'a, ()>,
        my_gen: u64,
        lease: &mut DisplayLease,
    ) -> (std::sync::MutexGuard<'a, ()>, bool) {
        if !lease.pending_primary_restore {
            return (op_guard, true);
        }
        let Some(orig_primary) = lease
            .original_primary_device
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        else {
            lease.pending_primary_restore = false;
            lease.original_primary_device = None;
            lease.original_monitor_positions.clear();
            return (op_guard, true);
        };

        let live_monitors = enumerate_monitors();
        let already_satisfied = live_monitors
            .iter()
            .find(|m| m.device_name.eq_ignore_ascii_case(&orig_primary))
            .is_none_or(|m| m.is_primary);
        if already_satisfied {
            lease.pending_primary_restore = false;
            lease.original_primary_device = None;
            lease.original_monitor_positions.clear();
            return (op_guard, true);
        }

        let Some(targets) = plan_restore_original_primary(
            &live_monitors,
            &orig_primary,
            &lease.original_monitor_positions,
        ) else {
            lease.pending_primary_restore = false;
            lease.original_primary_device = None;
            lease.original_monitor_positions.clear();
            return (op_guard, true);
        };

        if let Err(err) = windows_impl::apply_monitor_primary_layout_win32(&targets) {
            warn!(
                "Failed to restore original Windows primary monitor '{}' (from virtual '{}'): {err:#}",
                orig_primary, lease.device_name
            );
            return (op_guard, false);
        }

        let (op_guard, verified_primary) = self.with_unlocked_poll(op_guard, || {
            poll_until_monitor_is_primary_interruptible(
                &orig_primary,
                std::time::Duration::from_millis(600),
                std::time::Duration::from_millis(30),
                enumerate_monitors,
                || self.op_generation.load(Ordering::Acquire) != my_gen,
            )
        });

        let confirmed = verified_primary.is_some()
            || enumerate_monitors()
                .iter()
                .find(|m| m.device_name.eq_ignore_ascii_case(&orig_primary))
                .is_none_or(|m| m.is_primary);
        if confirmed {
            info!(
                "Restored original Windows primary monitor '{}' (released temporary primary '{}')",
                orig_primary, lease.device_name
            );
            lease.pending_primary_restore = false;
            lease.original_primary_device = None;
            lease.original_monitor_positions.clear();
            (op_guard, true)
        } else {
            warn!(
                "Original Windows primary monitor '{}' was still not primary in live topology after layout commit",
                orig_primary
            );
            (op_guard, false)
        }
    }

    #[cfg(windows)]
    fn try_auto_detach_win32<'a>(
        &'a self,
        op_guard: std::sync::MutexGuard<'a, ()>,
        my_gen: u64,
        dev_name: &str,
    ) -> (std::sync::MutexGuard<'a, ()>, bool) {
        let live_monitors = enumerate_monitors();
        if !can_safely_detach_virtual_display(dev_name, &live_monitors) {
            info!(
                "Skipping virtual display auto-detach for '{}': safety invariant not met (active_monitors={})",
                dev_name,
                live_monitors.len()
            );
            return (op_guard, false);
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
            return (op_guard, false);
        }

        // Release `op_lock` across the detach settle sleep wait while keeping `op_in_flight` true
        // so concurrent callers never freeze for up to DETACH_SETTLE_MAX_WAIT!
        let (op_guard, confirmed_gone) = self.with_unlocked_poll(op_guard, || {
            poll_until_virtual_monitor_detached_interruptible(
                dev_name,
                DETACH_SETTLE_MAX_WAIT,
                std::time::Duration::from_millis(40),
                enumerate_monitors,
                || self.op_generation.load(Ordering::Acquire) != my_gen,
            )
        });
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
        (op_guard, true)
    }

    /// Retries any pending orphaned recovery snapshots upon a `WM_DISPLAYCHANGE` notification
    /// (e.g. a previously detached display just reattached), while skipping any display currently
    /// owned by an active remote session and guarding against re-entrant `WM_DISPLAYCHANGE`.
    ///
    /// Checks `op_in_flight` and uses non-blocking `op_lock.try_lock()` so `WM_DISPLAYCHANGE`
    /// messages triggered synchronously or asynchronously by Vela's own `ensure_display` /
    /// `set_placement` / `restore_and_release` (including during unlocked `poll_until_*` sleeps!)
    /// never deadlock the Win32 GUI thread and NEVER self-sabotage an in-flight display mutation.
    pub fn retry_pending_recovery_on_display_change(&self) -> Option<SnapshotRestoreStatus> {
        if self.op_in_flight.load(Ordering::Acquire) > 0 {
            return None;
        }
        let Ok(_op_guard) = self.op_lock.try_lock() else {
            return None;
        };
        if self.op_in_flight.load(Ordering::Acquire) > 0 {
            return None;
        }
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
        let _ = recover_orphaned_leases_excluding(active_dev.as_deref());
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
    fn ensure_display_win32_locked<'a>(
        &'a self,
        mut op_guard: std::sync::MutexGuard<'a, ()>,
        my_gen: u64,
        norm: VirtualDisplaySpec,
    ) -> VirtualDisplayResult {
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
        // Write-before-mutate (D4): persist a PendingAttach DisplayLease BEFORE invoking CCD/GDI
        // re-attach so a crash right after bringing the virtual display online still recovers cleanly
        // on restart without touching any pre-existing user virtual displays.
        let lease_path = config::vdd_display_lease_path(crate::service::is_running_as_system());
        let cur_lease_gen = self.lease_generation.load(Ordering::Acquire);
        let pre_existing_virtuals: Vec<String> = monitors
            .iter()
            .filter(|m| m.is_virtual)
            .map(|m| m.device_name.clone())
            .collect();
        let mut attached_by_vela_now = false;

        if virtual_mon.is_none() && driver.is_available() {
            let pending_lease = DisplayLease {
                lease_id: format!("vela-lease-{}-{}", std::process::id(), cur_lease_gen),
                generation: cur_lease_gen,
                owner_pid: std::process::id(),
                wts_session_id: crate::service::current_windows_session_id(),
                stable_device_id: String::new(),
                device_name: String::new(),
                created_by_vela: true,
                auto_detach_allowed: self.auto_detach_virtual_display(),
                pre_existing_virtual_devices: pre_existing_virtuals.clone(),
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
                pending_detach: self.auto_detach_virtual_display(),
                updated_unix_ms: config::current_unix_ms(),
            };
            if let Err(err) = upsert_display_lease_at(&lease_path, &pending_lease) {
                warn!(
                    "Failed to persist PendingAttach DisplayLease to {} before VDD re-attach: {err:#}",
                    lease_path.display()
                );
            }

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

            // Release `op_lock` across the multi-hundred-ms attach reconciliation + poll sleeps!
            // `op_in_flight` stays true (so WM_DISPLAYCHANGE / try_ensure_display fail-fast) and
            // `my_gen` cancels polls immediately if a disconnect/restore supersedes this attach.
            let (next_guard, attached_mon) = self.with_unlocked_poll(op_guard, || {
                reconcile_virtual_display_attach(
                    REATTACH_MAX_ATTEMPTS,
                    post_detach_wait,
                    enumerate_monitors,
                    crate::display::is_monitor_capture_ready,
                    |attempt| {
                        if self.op_generation.load(Ordering::Acquire) != my_gen {
                            return None;
                        }
                        info!(
                            "VDD attach reconciliation attempt {attempt}/{REATTACH_MAX_ATTEMPTS} (driver={:?}, preferred={:?})",
                            driver, preferred_dev
                        );

                        // 1. Modern CCD targeted re-attach FIRST (native WDDM/IddCx path on Win10/11).
                        let ccd_res = {
                            let _mut_lock = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
                            if self.op_generation.load(Ordering::Acquire) != my_gen {
                                return None;
                            }
                            windows_impl::reattach_virtual_display_ccd_win32(preferred_dev.as_deref())
                        };
                        match ccd_res {
                            Ok(true) => {
                                if let Some(vm) = poll_until_virtual_monitor_ready_interruptible(
                                    std::time::Duration::from_millis(1200),
                                    std::time::Duration::from_millis(50),
                                    enumerate_monitors,
                                    crate::display::is_monitor_capture_ready,
                                    || self.op_generation.load(Ordering::Acquire) != my_gen,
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

                        if self.op_generation.load(Ordering::Acquire) != my_gen {
                            return None;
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
                            let gdi_res = {
                                let _mut_lock =
                                    self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
                                if self.op_generation.load(Ordering::Acquire) != my_gen {
                                    return None;
                                }
                                windows_impl::reattach_virtual_display_win32(
                                    &detached_dev,
                                    safe_w,
                                    safe_h,
                                    safe_hz,
                                    attach_x,
                                    attach_y,
                                )
                            };
                            match gdi_res {
                                Ok(()) => {
                                    if let Some(vm) = poll_until_virtual_monitor_ready_interruptible(
                                        std::time::Duration::from_millis(800),
                                        std::time::Duration::from_millis(50),
                                        enumerate_monitors,
                                        crate::display::is_monitor_capture_ready,
                                        || self.op_generation.load(Ordering::Acquire) != my_gen,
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
                )
            });
            op_guard = next_guard;
            virtual_mon = attached_mon;

            // Abort cleanly if a concurrent restore/disconnect superseded this attach during sleep!
            if self.op_generation.load(Ordering::Acquire) != my_gen {
                return VirtualDisplayResult::FallbackPhysical {
                    driver_detected: driver,
                    monitor: primary,
                    reason: "virtual display attach superseded by newer display operation"
                        .to_string(),
                };
            }

            if virtual_mon.is_some() {
                attached_by_vela_now = true;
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
            } else {
                remove_display_lease_at(&lease_path, PENDING_ATTACH_LEASE_KEY);
            }
        }

        let (mut target, is_virtual) = match virtual_mon {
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

        // Determine whether this virtual display is Vela-created (re-attached now or adopted from
        // an existing Vela lease) vs a user's pre-existing virtual display (NEVER auto-detached!).
        let prior_disk_lease = load_display_leases_from(&lease_path)
            .remove(&normalize_device_key(&target.device_name));
        let (prior_mem_created, prior_mem_primary_restore, prior_mem_hdr_restore) = self
            .state
            .lock()
            .ok()
            .and_then(|g| {
                g.active_lease.as_ref().and_then(|l| {
                    l.device_name
                        .eq_ignore_ascii_case(&target.device_name)
                        .then(|| {
                            (
                                l.created_by_vela,
                                l.pending_primary_restore.then(|| {
                                    (
                                        l.original_primary_device.clone(),
                                        l.original_monitor_positions.clone(),
                                    )
                                }),
                                l.pending_hdr_restore.then_some(l.original_hdr_enabled),
                            )
                        })
                })
            })
            .unwrap_or((false, None, None));
        let prior_primary_restore = prior_mem_primary_restore.or_else(|| {
            prior_disk_lease
                .as_ref()
                .filter(|l| l.pending_primary_restore)
                .map(|l| {
                    (
                        l.original_primary_device.clone(),
                        l.original_monitor_positions.clone(),
                    )
                })
        });
        let prior_hdr_restore = prior_mem_hdr_restore.or_else(|| {
            prior_disk_lease
                .as_ref()
                .filter(|l| l.pending_hdr_restore)
                .map(|l| l.original_hdr_enabled)
        });
        let (
            saved_original_primary_device,
            saved_original_monitor_positions,
            saved_pending_primary_restore,
        ) = match prior_primary_restore {
            Some((orig_dev, orig_pos)) => (orig_dev, orig_pos, true),
            None => (None, Vec::new(), false),
        };
        let (saved_pending_hdr_restore, saved_original_hdr_enabled) = match prior_hdr_restore {
            Some(orig_hdr) => (true, orig_hdr),
            None => (false, None),
        };
        let created_by_vela = is_virtual
            && (attached_by_vela_now
                || prior_mem_created
                || prior_disk_lease.as_ref().is_some_and(|l| l.created_by_vela));
        let stable_id = crate::display::stable_device_id_for_device(&target.device_name)
            .unwrap_or_else(|| crate::display::fallback_stable_device_id(&target));

        // Snapshot original DEVMODEW & DPI scale before the first mutation of this target,
        // and persist BOTH DisplaySnapshot and DisplayLease atomically to disk BEFORE mutating.
        let mut lease_snapshot_for_disk: Option<DisplaySnapshot> = None;
        {
            let recovery_path =
                config::vdd_recovery_snapshot_path(crate::service::is_running_as_system());
            let dev_key = normalize_device_key(&target.device_name);
            if let Ok(mut guard) = self.state.lock() {
                if let Some(existing) = guard.snapshots.get_mut(&dev_key) {
                    existing.pending_mode_restore = true;
                    existing.pending_dpi_restore = existing.dpi_scale_rel.is_some();
                    let _ = save_recovery_snapshot_to(&recovery_path, existing);
                    lease_snapshot_for_disk = Some(existing.clone());
                } else if let Some(mut persisted) =
                    load_recovery_snapshots_from(&recovery_path).remove(&dev_key)
                    && persisted.has_pending_restore()
                {
                    persisted.pending_mode_restore = true;
                    persisted.pending_dpi_restore = persisted.dpi_scale_rel.is_some();
                    let _ = save_recovery_snapshot_to(&recovery_path, &persisted);
                    lease_snapshot_for_disk = Some(persisted.clone());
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
                    lease_snapshot_for_disk = Some(orig_snap.clone());
                    guard.original_devmodes.insert(dev_key.clone(), orig_dm);
                    guard.snapshots.insert(dev_key, orig_snap);
                }
            }
        }
        let auto_detach_allowed = created_by_vela && self.auto_detach_virtual_display();
        let mut active_lease_record = DisplayLease {
            lease_id: prior_disk_lease
                .as_ref()
                .map(|l| l.lease_id.clone())
                .unwrap_or_else(|| format!("vela-lease-{}-{}", std::process::id(), cur_lease_gen)),
            generation: cur_lease_gen,
            owner_pid: std::process::id(),
            wts_session_id: crate::service::current_windows_session_id(),
            stable_device_id: stable_id,
            device_name: target.device_name.clone(),
            created_by_vela,
            auto_detach_allowed,
            pre_existing_virtual_devices: pre_existing_virtuals,
            original_snapshot: lease_snapshot_for_disk.clone(),
            original_primary_device: saved_original_primary_device,
            original_monitor_positions: saved_original_monitor_positions,
            pending_primary_restore: saved_pending_primary_restore,
            pending_hdr_restore: saved_pending_hdr_restore,
            original_hdr_enabled: saved_original_hdr_enabled,
            status: DisplayLeaseStatus::Active,
            pending_window_evacuation: is_virtual,
            pending_mode_restore: lease_snapshot_for_disk
                .as_ref()
                .is_some_and(DisplaySnapshot::needs_mode_restore),
            pending_dpi_restore: lease_snapshot_for_disk
                .as_ref()
                .is_some_and(DisplaySnapshot::needs_dpi_restore),
            pending_detach: auto_detach_allowed,
            updated_unix_ms: config::current_unix_ms(),
        };
        if active_lease_record.pending_primary_restore && !self.virtual_display_as_primary() {
            let (next_guard, restored) =
                self.try_restore_original_primary_win32(op_guard, my_gen, &mut active_lease_record);
            op_guard = next_guard;
            if self.op_generation.load(Ordering::Acquire) != my_gen {
                return VirtualDisplayResult::FallbackPhysical {
                    driver_detected: driver,
                    monitor: primary,
                    reason: "virtual display primary restore superseded by newer display operation"
                        .to_string(),
                };
            }
            if restored {
                monitors = enumerate_monitors();
                if let Some(refreshed) = monitors
                    .iter()
                    .find(|m| m.device_name.eq_ignore_ascii_case(&target.device_name))
                    .cloned()
                {
                    target = refreshed;
                }
            }
        }
        if let Err(err) = upsert_display_lease_at(&lease_path, &active_lease_record) {
            warn!(
                "Failed to persist Active DisplayLease to {} before mode/DPI mutation: {err:#}",
                lease_path.display()
            );
        }
        if let Ok(mut guard) = self.state.lock() {
            guard.active_lease = Some(active_lease_record.clone());
            if is_virtual {
                guard.detach_candidate_device = Some(target.device_name.clone());
                guard.detach_candidate_created_by_vela = created_by_vela;
            }
        }

        let modes = windows_impl::enumerate_modes_win32(&target.device_name);
        let main_bounds = compute_physical_desktop_bounds(&monitors).unwrap_or((0, 0, 1920, 1080));
        // Keep an already-primary virtual display anchored at `(0, 0)` while resizing/rotating so
        // Win32 GDI never rejects non-zero coordinates for the active primary monitor.
        let apply_plan = build_mode_apply_plan(
            &modes,
            norm,
            main_bounds,
            (target.left, target.top),
            is_virtual && !target.is_primary,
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

        // Verify LIVE OS end-state after applying changes WITHOUT holding `op_lock` across the
        // 400-850ms poll sleep wait so concurrent queries/disconnects never freeze OS threads!
        let (next_guard, final_monitor_opt) = self.with_unlocked_poll(op_guard, || {
            let mut opt = if let Some(step) = applied_step {
                poll_until_monitor_matches_mode_interruptible(
                    &target.device_name,
                    step.width,
                    step.height,
                    std::time::Duration::from_millis(400),
                    std::time::Duration::from_millis(30),
                    enumerate_monitors,
                    || self.op_generation.load(Ordering::Acquire) != my_gen,
                )
            } else {
                enumerate_monitors()
                    .into_iter()
                    .find(|m| m.device_name.eq_ignore_ascii_case(&target.device_name))
            };

            if is_virtual && self.op_generation.load(Ordering::Acquire) == my_gen {
                let target_ready = opt.as_ref().is_some_and(|m| {
                    m.is_virtual
                        && m.width >= 360
                        && m.height >= 360
                        && crate::display::is_monitor_capture_ready(&m.device_name)
                });
                if !target_ready {
                    opt = poll_until_virtual_monitor_ready_interruptible(
                        std::time::Duration::from_millis(450),
                        std::time::Duration::from_millis(45),
                        enumerate_monitors,
                        crate::display::is_monitor_capture_ready,
                        || self.op_generation.load(Ordering::Acquire) != my_gen,
                    );
                }
            }
            opt
        });
        op_guard = next_guard;
        let _ = &op_guard;

        if self.op_generation.load(Ordering::Acquire) != my_gen {
            return VirtualDisplayResult::FallbackPhysical {
                driver_detected: driver,
                monitor: primary,
                reason: "virtual display mode verification superseded by newer display operation"
                    .to_string(),
            };
        }

        let Some(mut final_monitor) = final_monitor_opt else {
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

        // Opt-in temporary primary promotion (write-before-mutate): persist original primary and
        // multi-monitor layout into DisplayLease BEFORE mutating Windows primary, then verify via
        // live `enumerate_monitors()`. Failures log a clear warning without breaking streaming.
        if is_virtual && self.virtual_display_as_primary() && !final_monitor.is_primary {
            let live_monitors = enumerate_monitors();
            if let Some((orig_primary, saved_positions, promoted_positions)) =
                plan_promote_monitor_to_primary(&live_monitors, &final_monitor.device_name)
            {
                let mut lease_for_promote = None;
                if let Ok(mut guard) = self.state.lock()
                    && let Some(ref mut lease) = guard.active_lease
                {
                    lease.device_name = final_monitor.device_name.clone();
                    lease.original_primary_device = Some(orig_primary.clone());
                    lease.original_monitor_positions = saved_positions;
                    lease.pending_primary_restore = true;
                    lease.updated_unix_ms = config::current_unix_ms();
                    lease_for_promote = Some(lease.clone());
                }
                if let Some(ref lease) = lease_for_promote
                    && let Err(err) = upsert_display_lease_at(&lease_path, lease)
                {
                    warn!(
                        "Failed to persist pending_primary_restore DisplayLease before promoting '{}': {err:#}",
                        final_monitor.device_name
                    );
                }

                match windows_impl::apply_monitor_primary_layout_win32(&promoted_positions) {
                    Ok(()) => {
                        let (next_guard, promoted_mon) = self.with_unlocked_poll(op_guard, || {
                            poll_until_monitor_is_primary_interruptible(
                                &final_monitor.device_name,
                                std::time::Duration::from_millis(600),
                                std::time::Duration::from_millis(30),
                                enumerate_monitors,
                                || self.op_generation.load(Ordering::Acquire) != my_gen,
                            )
                        });
                        op_guard = next_guard;
                        let _ = &op_guard;

                        if self.op_generation.load(Ordering::Acquire) != my_gen {
                            return VirtualDisplayResult::FallbackPhysical {
                                driver_detected: driver,
                                monitor: primary,
                                reason: "virtual display primary promotion superseded by newer display operation"
                                    .to_string(),
                            };
                        }

                        if let Some(promoted) = promoted_mon {
                            info!(
                                "Temporarily promoted virtual display '{}' to Windows primary (saved original primary '{}')",
                                promoted.device_name, orig_primary
                            );
                            final_monitor = promoted;
                        } else {
                            warn!(
                                "Virtual display '{}' primary promotion returned ok but live OS enumeration did not confirm primary; continuing streaming",
                                final_monitor.device_name
                            );
                            let check_live = enumerate_monitors();
                            let orig_still_primary = check_live.iter().any(|m| {
                                m.device_name.eq_ignore_ascii_case(&orig_primary) && m.is_primary
                            });
                            if orig_still_primary
                                && let Ok(mut guard) = self.state.lock()
                                && let Some(ref mut lease) = guard.active_lease
                            {
                                lease.pending_primary_restore = false;
                                lease.original_primary_device = None;
                                lease.original_monitor_positions.clear();
                                lease.updated_unix_ms = config::current_unix_ms();
                                let _ = upsert_display_lease_at(&lease_path, lease);
                            }
                        }
                    }
                    Err(err) => {
                        warn!(
                            "Failed to temporarily promote virtual display '{}' to Windows primary (original '{}'): {err:#}; continuing streaming without primary promotion",
                            final_monitor.device_name, orig_primary
                        );
                        let check_live = enumerate_monitors();
                        let orig_still_primary = check_live.iter().any(|m| {
                            m.device_name.eq_ignore_ascii_case(&orig_primary) && m.is_primary
                        });
                        if orig_still_primary
                            && let Ok(mut guard) = self.state.lock()
                            && let Some(ref mut lease) = guard.active_lease
                        {
                            lease.pending_primary_restore = false;
                            lease.original_primary_device = None;
                            lease.original_monitor_positions.clear();
                            lease.updated_unix_ms = config::current_unix_ms();
                            let _ = upsert_display_lease_at(&lease_path, lease);
                        }
                    }
                }
            }
        }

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
                guard.detach_candidate_created_by_vela = created_by_vela;
            }
            if let Some(ref mut lease) = guard.active_lease {
                lease.device_name = final_monitor.device_name.clone();
                lease.updated_unix_ms = config::current_unix_ms();
                let _ = upsert_display_lease_at(&lease_path, lease);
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
        AdvancedColorInfo, CcdVirtualPathCandidate, DISPLAY_CLASS_REGISTRY_SUBKEY,
        DisplayModeCandidate, DisplaySnapshot, SESSION_MANAGER_REGISTRY_SUBKEY,
        SUDOVDA_REGISTRY_SUBKEY, SavedMonitorPosition, VddDevnodeEvidence, VddDriverKind,
        VddProbeEvidence, WIN32_DM_BITSPERPEL, WIN32_DM_DISPLAYFREQUENCY,
        WIN32_DM_DISPLAYORIENTATION, WIN32_DM_PELSHEIGHT, WIN32_DM_PELSWIDTH, WIN32_DM_POSITION,
        compute_relative_dpi_scale_step, decode_advanced_color_flags,
        decode_ccd_sdr_white_level_nits, detect_driver_kind, devmode_already_matches,
        disp_change_code_name, filter_vdd_pending_rename_entries, parse_utf16_multi_sz,
        preserved_primary_layout_dm_fields, primary_layout_mode_survived,
        rank_ccd_virtual_path_candidates,
    };
    use crate::display::{
        enumerate_monitors, is_monitor_capture_ready, is_virtual_display_adapter,
    };
    use tracing::{info, warn};
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_DEVNODE_STATUS_FLAGS, CM_Get_DevNode_Status, CM_PROB, CM_PROB_NEED_RESTART,
        CR_ACCESS_DENIED, CR_SUCCESS, DIGCF_PRESENT, DN_HAS_PROBLEM, DN_NEED_RESTART,
        SP_DEVINFO_DATA, SPDRP_DEVICEDESC, SPDRP_FRIENDLYNAME, SPDRP_HARDWAREID,
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
        SetupDiGetDeviceRegistryPropertyW,
    };
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_ADAPTER_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
        DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
        DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
        DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE, DISPLAYCONFIG_DEVICE_INFO_TYPE,
        DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_MODE_INFO,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE,
        DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE_0, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
        DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo,
        GetDisplayConfigBufferSizes, QDC_ALL_PATHS, QDC_ONLY_ACTIVE_PATHS,
        QUERY_DISPLAY_CONFIG_FLAGS, QueryDisplayConfig, SDC_ALLOW_CHANGES, SDC_APPLY,
        SDC_TOPOLOGY_EXTEND, SDC_USE_SUPPLIED_DISPLAY_CONFIG, SetDisplayConfig,
    };
    use windows::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, LUID,
        POINTL,
    };
    use windows::Win32::Graphics::Gdi::{
        CDS_NORESET, CDS_SET_PRIMARY, CDS_TYPE, CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW,
        DEVMODE_DISPLAY_ORIENTATION, DEVMODE_FIELD_FLAGS, DEVMODEW, DISP_CHANGE_SUCCESSFUL,
        DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICEW, DM_BITSPERPEL, DM_DISPLAYFREQUENCY,
        DM_DISPLAYORIENTATION, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION, EDS_ROTATEDMODE,
        ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS, ENUM_DISPLAY_SETTINGS_MODE,
        ENUM_REGISTRY_SETTINGS, EnumDisplayDevicesW, EnumDisplaySettingsExW, EnumDisplaySettingsW,
    };

    const _: () = {
        assert!(WIN32_DM_POSITION == DM_POSITION.0);
        assert!(WIN32_DM_DISPLAYORIENTATION == DM_DISPLAYORIENTATION.0);
        assert!(WIN32_DM_BITSPERPEL == DM_BITSPERPEL.0);
        assert!(WIN32_DM_PELSWIDTH == DM_PELSWIDTH.0);
        assert!(WIN32_DM_PELSHEIGHT == DM_PELSHEIGHT.0);
        assert!(WIN32_DM_DISPLAYFREQUENCY == DM_DISPLAYFREQUENCY.0);
    };
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, RRF_RT_REG_MULTI_SZ, RRF_RT_REG_SZ,
        RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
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

    /// Checks whether `HKLM\SOFTWARE\SudoMaker\SudoVDA` exists on the machine, distinguishing
    /// `ERROR_ACCESS_DENIED` from absence.
    pub fn has_sudovda_registry_key_detailed() -> (bool, bool) {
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
            (true, false)
        } else if status == ERROR_ACCESS_DENIED {
            (false, true)
        } else {
            (false, false)
        }
    }

    /// Checks whether `HKLM\SOFTWARE\SudoMaker\SudoVDA` exists on the machine.
    pub fn has_sudovda_registry_key() -> bool {
        has_sudovda_registry_key_detailed().0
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

    /// Scans `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\PendingFileRenameOperations`
    /// for entries that explicitly reference known VDD binaries/packages (100% read-only).
    fn scan_pending_vdd_reboot_files_win32() -> (Vec<String>, bool) {
        let subkey = to_wide_null(SESSION_MANAGER_REGISTRY_SUBKEY);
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
        if status == ERROR_ACCESS_DENIED {
            return (Vec::new(), true);
        }
        if status != ERROR_SUCCESS {
            return (Vec::new(), false);
        }
        let val_w = to_wide_null("PendingFileRenameOperations");
        let mut required_bytes: u32 = 0;
        let size_rc = unsafe {
            RegGetValueW(
                hkey,
                PCWSTR::null(),
                PCWSTR::from_raw(val_w.as_ptr()),
                RRF_RT_REG_MULTI_SZ,
                None,
                None,
                Some(&mut required_bytes),
            )
        };
        if size_rc != ERROR_SUCCESS || required_bytes == 0 {
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            return (Vec::new(), size_rc == ERROR_ACCESS_DENIED);
        }
        let capped_bytes = required_bytes.min(64 * 1024) as usize;
        let mut buf = vec![0u16; capped_bytes.div_ceil(2) + 2];
        let mut actual_bytes = (buf.len() * std::mem::size_of::<u16>()) as u32;
        let read_rc = unsafe {
            RegGetValueW(
                hkey,
                PCWSTR::null(),
                PCWSTR::from_raw(val_w.as_ptr()),
                RRF_RT_REG_MULTI_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut actual_bytes),
            )
        };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if read_rc != ERROR_SUCCESS {
            return (Vec::new(), read_rc == ERROR_ACCESS_DENIED);
        }
        let all_entries = parse_utf16_multi_sz(&buf);
        (filter_vdd_pending_rename_entries(&all_entries), false)
    }

    /// Scans `HKLM\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-...}` subkeys and reports
    /// `(drivers, scan_ok, access_denied)`.
    fn scan_display_class_registry_evidence_win32() -> (Vec<(VddDriverKind, String)>, bool, bool) {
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
        if status == ERROR_ACCESS_DENIED {
            return (Vec::new(), false, true);
        }
        if status != ERROR_SUCCESS {
            return (Vec::new(), false, false);
        }

        let mut drivers = Vec::new();
        let mut access_denied = false;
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
            if enum_rc == ERROR_ACCESS_DENIED {
                access_denied = true;
                break;
            }
            if enum_rc != ERROR_SUCCESS {
                break;
            }
            idx += 1;

            let subkey_name = utf16_z_to_string(&name_buf[..name_len as usize]);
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
            if open_rc == ERROR_ACCESS_DENIED {
                access_denied = true;
                continue;
            }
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
            if kind.is_available() {
                let detail = if !desc.trim().is_empty() {
                    format!("{subkey_name}:{}", desc.trim())
                } else {
                    format!("{subkey_name}:{}", matching_id.trim())
                };
                drivers.push((kind, detail));
            }
        }

        unsafe {
            let _ = RegCloseKey(class_key);
        }
        (drivers, true, access_denied)
    }

    /// Scans `HKLM\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-...}` subkeys so installed
    /// IddCx virtual display drivers (MTT VDD, SudoVDA, Parsec VDD, IddSampleDriver) are detected
    /// reliably even inside RDP sessions or while the virtual monitor output is detached.
    pub fn detect_driver_from_display_class_registry_win32() -> VddDriverKind {
        scan_display_class_registry_evidence_win32()
            .0
            .into_iter()
            .map(|(k, _)| k)
            .max_by_key(|k| k.priority())
            .unwrap_or(VddDriverKind::None)
    }

    fn read_devnode_property_string(
        hdevinfo: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
        dev_data: &SP_DEVINFO_DATA,
        prop: windows::Win32::Devices::DeviceAndDriverInstallation::SETUP_DI_REGISTRY_PROPERTY,
    ) -> String {
        let mut buf = [0u8; 512];
        let mut required: u32 = 0;
        let ok = unsafe {
            SetupDiGetDeviceRegistryPropertyW(
                hdevinfo,
                dev_data,
                prop,
                None,
                Some(&mut buf),
                Some(&mut required),
            )
            .is_ok()
        };
        if !ok {
            return String::new();
        }
        let u16_slice: Vec<u16> = buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        if prop == SPDRP_HARDWAREID {
            parse_utf16_multi_sz(&u16_slice).join(" ")
        } else {
            utf16_z_to_string(&u16_slice)
        }
    }

    /// Read-only SetupAPI / CfgMgr32 scan over present Display-class devnodes (`{4d36e968-...}`).
    /// Returns `(vdd_devnodes, scan_ok, access_denied)`.
    fn scan_display_devnodes_win32() -> (Vec<VddDevnodeEvidence>, bool, bool) {
        let display_class_guid =
            windows_core::GUID::from_u128(0x4d36e968_e325_11ce_bfc1_08002be10318);
        let hdevinfo = match unsafe {
            SetupDiGetClassDevsW(
                Some(&display_class_guid),
                PCWSTR::null(),
                None,
                DIGCF_PRESENT,
            )
        } {
            Ok(h) if !h.is_invalid() => h,
            Err(err) => {
                let denied = err.code() == windows_core::HRESULT::from_win32(ERROR_ACCESS_DENIED.0);
                return (Vec::new(), false, denied);
            }
            Ok(_) => return (Vec::new(), false, false),
        };

        let mut devnodes = Vec::new();
        let mut access_denied = false;
        let mut idx = 0u32;
        while idx < 128 {
            let mut dev_data = SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if let Err(err) = unsafe { SetupDiEnumDeviceInfo(hdevinfo, idx, &mut dev_data) } {
                if err.code() == windows_core::HRESULT::from_win32(ERROR_NO_MORE_ITEMS.0) {
                    break;
                }
                if err.code() == windows_core::HRESULT::from_win32(ERROR_ACCESS_DENIED.0) {
                    access_denied = true;
                }
                break;
            }
            idx += 1;

            let desc = read_devnode_property_string(hdevinfo, &dev_data, SPDRP_DEVICEDESC);
            let friendly = read_devnode_property_string(hdevinfo, &dev_data, SPDRP_FRIENDLYNAME);
            let hwid = read_devnode_property_string(hdevinfo, &dev_data, SPDRP_HARDWAREID);
            let label = if !friendly.trim().is_empty() {
                friendly
            } else {
                desc.clone()
            };
            let driver_kind = detect_driver_kind(&format!("{desc} {label}"), &hwid);
            if !driver_kind.is_available() {
                continue;
            }

            let mut status = CM_DEVNODE_STATUS_FLAGS(0);
            let mut problem = CM_PROB(0);
            let cr =
                unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, dev_data.DevInst, 0) };
            let (needs_restart, dev_denied, problem_code) = if cr == CR_SUCCESS {
                let has_problem = (status.0 & DN_HAS_PROBLEM.0) != 0;
                let restart = (status.0 & DN_NEED_RESTART.0) != 0
                    || (has_problem && problem == CM_PROB_NEED_RESTART);
                let prob_opt = if has_problem && problem != CM_PROB_NEED_RESTART {
                    Some(problem.0)
                } else {
                    None
                };
                (restart, false, prob_opt)
            } else if cr == CR_ACCESS_DENIED {
                access_denied = true;
                (false, true, None)
            } else {
                (false, false, None)
            };

            devnodes.push(VddDevnodeEvidence {
                driver_kind,
                needs_restart,
                access_denied: dev_denied,
                problem_code,
                detail: if !label.trim().is_empty() {
                    label.trim().to_string()
                } else {
                    hwid.trim().to_string()
                },
            });
        }

        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(hdevinfo);
        }
        (devnodes, true, access_denied)
    }

    /// Scans all Win32 display adapters (including inactive/detached ones) and collects all
    /// detected VDD entries.
    fn scan_all_adapter_drivers_win32() -> (Vec<(VddDriverKind, String)>, bool) {
        let mut drivers = Vec::new();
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

            let dev_name = utf16_z_to_string(&dd.DeviceName);
            let adapter_str = utf16_z_to_string(&dd.DeviceString);
            let device_id = utf16_z_to_string(&dd.DeviceID);
            let k1 = detect_driver_kind(&adapter_str, &device_id);
            if k1.is_available() {
                drivers.push((k1, format!("{dev_name}:{adapter_str}")));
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
                if k2.is_available() {
                    drivers.push((k2, format!("{dev_name}:{mon_str}")));
                }
            }
        }
        (drivers, idx > 0)
    }

    /// Scans all Win32 display adapters (including inactive/detached ones) to classify installed VDDs.
    pub fn detect_driver_from_all_adapters_win32() -> VddDriverKind {
        scan_all_adapter_drivers_win32()
            .0
            .into_iter()
            .map(|(k, _)| k)
            .max_by_key(|k| k.priority())
            .unwrap_or(VddDriverKind::None)
    }

    /// Collects all read-only OS evidence required by [`super::evaluate_vdd_health`].
    pub fn collect_vdd_probe_evidence_win32(
        checked_generation: u64,
        is_rdp: bool,
    ) -> VddProbeEvidence {
        let monitors = enumerate_monitors();
        let capture_ready_devices: Vec<String> = monitors
            .iter()
            .filter(|m| m.is_virtual && is_monitor_capture_ready(&m.device_name))
            .map(|m| m.device_name.clone())
            .collect();
        let (adapter_drivers, adapter_scan_ok) = scan_all_adapter_drivers_win32();
        let (devnodes, devnode_scan_ok, devnode_access_denied) = scan_display_devnodes_win32();
        let (registry_class_drivers, registry_scan_ok, class_reg_denied) =
            scan_display_class_registry_evidence_win32();
        let (sudovda_reg_key_present, sudovda_reg_denied) = has_sudovda_registry_key_detailed();
        let (pending_reboot_files, pending_reg_denied) = scan_pending_vdd_reboot_files_win32();

        VddProbeEvidence {
            checked_generation,
            is_rdp,
            monitors,
            capture_ready_devices,
            adapter_drivers,
            devnodes,
            registry_class_drivers,
            sudovda_reg_key_present,
            registry_access_denied: class_reg_denied || sudovda_reg_denied || pending_reg_denied,
            devnode_access_denied,
            adapter_scan_ok,
            registry_scan_ok,
            devnode_scan_ok,
            pending_reboot_files,
            probe_timeout_ms: None,
            probe_error: None,
            unsupported_platform: false,
        }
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

    /// Atomically promotes a target monitor to Windows primary at `(0, 0)` and shifts every active
    /// monitor to its planned desktop coordinates via staged `ChangeDisplaySettingsExW` followed by
    /// a single `ChangeDisplaySettingsExW(NULL, NULL, NULL, 0, NULL)` commit.
    pub fn apply_monitor_primary_layout_win32(
        targets: &[SavedMonitorPosition],
    ) -> anyhow::Result<()> {
        if targets.is_empty() {
            anyhow::bail!("empty monitor layout target list");
        }
        // Stage the new primary at (0, 0) first, then every secondary monitor with CDS_NORESET,
        // and commit atomically once all devices are staged.
        let ordered = targets
            .iter()
            .filter(|t| t.is_primary)
            .chain(targets.iter().filter(|t| !t.is_primary));

        let mut staged_targets: Vec<(&SavedMonitorPosition, Vec<u16>, DEVMODEW, CDS_TYPE)> =
            Vec::with_capacity(targets.len());

        for target in ordered {
            let dev_w = to_wide_null(&target.device_name);
            let mut dm = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let ok = unsafe {
                EnumDisplaySettingsW(
                    PCWSTR::from_raw(dev_w.as_ptr()),
                    ENUM_CURRENT_SETTINGS,
                    &mut dm,
                )
                .as_bool()
            };
            if !ok {
                anyhow::bail!(
                    "EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS) failed for '{}'",
                    target.device_name
                );
            }
            let cur_orient = unsafe { dm.Anonymous1.Anonymous2.dmDisplayOrientation.0 };
            dm.Anonymous1.Anonymous2.dmPosition = POINTL {
                x: target.pos_x,
                y: target.pos_y,
            };
            dm.dmFields = DEVMODE_FIELD_FLAGS(preserved_primary_layout_dm_fields(
                dm.dmFields.0,
                dm.dmPelsWidth,
                dm.dmPelsHeight,
                dm.dmDisplayFrequency,
                cur_orient,
                dm.dmBitsPerPel,
            ));
            let primary_flag = if target.is_primary {
                CDS_SET_PRIMARY
            } else {
                CDS_TYPE(0)
            };
            let staged = unsafe {
                ChangeDisplaySettingsExW(
                    PCWSTR::from_raw(dev_w.as_ptr()),
                    Some(&raw const dm),
                    None,
                    CDS_UPDATEREGISTRY | CDS_NORESET | primary_flag,
                    None,
                )
            };
            if staged != DISP_CHANGE_SUCCESSFUL {
                anyhow::bail!(
                    "ChangeDisplaySettingsExW stage failed for '{}' (pos=({}, {}), primary={}): code={} ({})",
                    target.device_name,
                    target.pos_x,
                    target.pos_y,
                    target.is_primary,
                    staged.0,
                    disp_change_code_name(staged.0)
                );
            }
            staged_targets.push((target, dev_w, dm, primary_flag));
        }

        let committed =
            unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
        if committed != DISP_CHANGE_SUCCESSFUL {
            anyhow::bail!(
                "ChangeDisplaySettingsExW atomic primary layout commit failed: code={} ({})",
                committed.0,
                disp_change_code_name(committed.0)
            );
        }

        // Verify end-state on every staged monitor: if Windows silently reloaded a stale registry
        // mode (e.g. reverting 3840x2160@60Hz to 1920x1080@120Hz), re-apply the expected mode once
        // and confirm via read-back.
        for (target, dev_w, expected_dm, primary_flag) in &staged_targets {
            let mut actual_dm = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let read_ok = unsafe {
                EnumDisplaySettingsW(
                    PCWSTR::from_raw(dev_w.as_ptr()),
                    ENUM_CURRENT_SETTINGS,
                    &mut actual_dm,
                )
                .as_bool()
            };
            if !read_ok {
                warn!(
                    "Post-commit EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS) read-back failed for '{}'",
                    target.device_name
                );
                continue;
            }
            if primary_layout_mode_survived(
                expected_dm.dmPelsWidth,
                expected_dm.dmPelsHeight,
                expected_dm.dmDisplayFrequency,
                actual_dm.dmPelsWidth,
                actual_dm.dmPelsHeight,
                actual_dm.dmDisplayFrequency,
            ) {
                continue;
            }
            warn!(
                "Monitor '{}' (primary={}) silently reverted from {}x{}@{}Hz to {}x{}@{}Hz during primary layout commit; re-applying expected mode once",
                target.device_name,
                target.is_primary,
                expected_dm.dmPelsWidth,
                expected_dm.dmPelsHeight,
                expected_dm.dmDisplayFrequency,
                actual_dm.dmPelsWidth,
                actual_dm.dmPelsHeight,
                actual_dm.dmDisplayFrequency,
            );
            let mut reapply = unsafe {
                ChangeDisplaySettingsExW(
                    PCWSTR::from_raw(dev_w.as_ptr()),
                    Some(&raw const *expected_dm),
                    None,
                    CDS_UPDATEREGISTRY | *primary_flag,
                    None,
                )
            };
            if reapply != DISP_CHANGE_SUCCESSFUL {
                reapply = unsafe {
                    ChangeDisplaySettingsExW(
                        PCWSTR::from_raw(dev_w.as_ptr()),
                        Some(&raw const *expected_dm),
                        None,
                        CDS_TYPE(0),
                        None,
                    )
                };
            }
            let mut verify_dm = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let verify_ok = unsafe {
                EnumDisplaySettingsW(
                    PCWSTR::from_raw(dev_w.as_ptr()),
                    ENUM_CURRENT_SETTINGS,
                    &mut verify_dm,
                )
                .as_bool()
            };
            if reapply == DISP_CHANGE_SUCCESSFUL
                && verify_ok
                && primary_layout_mode_survived(
                    expected_dm.dmPelsWidth,
                    expected_dm.dmPelsHeight,
                    expected_dm.dmDisplayFrequency,
                    verify_dm.dmPelsWidth,
                    verify_dm.dmPelsHeight,
                    verify_dm.dmDisplayFrequency,
                )
            {
                info!(
                    "Re-applied and verified mode {}x{}@{}Hz on '{}' after primary layout commit",
                    verify_dm.dmPelsWidth,
                    verify_dm.dmPelsHeight,
                    verify_dm.dmDisplayFrequency,
                    target.device_name
                );
            } else {
                warn!(
                    "Re-apply of {}x{}@{}Hz on '{}' after primary layout revert did not stick (code={} {}, read_back_ok={}, actual={}x{}@{}Hz)",
                    expected_dm.dmPelsWidth,
                    expected_dm.dmPelsHeight,
                    expected_dm.dmDisplayFrequency,
                    target.device_name,
                    reapply.0,
                    disp_change_code_name(reapply.0),
                    verify_ok,
                    verify_dm.dmPelsWidth,
                    verify_dm.dmPelsHeight,
                    verify_dm.dmDisplayFrequency,
                );
            }
        }
        Ok(())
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

    /// Finds the CCD `(adapter_id, target_id)` matching a Win32 GDI device name (`\\.\DISPLAYx`).
    /// Note: Advanced Color and SDR White Level CCD queries operate on `targetInfo`, not `sourceInfo`.
    fn find_ccd_target_for_device(device_name: &str) -> Option<(LUID, u32)> {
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
                    return Some((path.targetInfo.adapterId, path.targetInfo.id));
                }
            }
        }
        None
    }

    /// Queries live Windows Advanced Color (HDR) support and enabled state via CCD
    /// `DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO`.
    pub fn get_advanced_color_info_win32(device_name: &str) -> Option<AdvancedColorInfo> {
        let (adapter_id, target_id) = find_ccd_target_for_device(device_name)?;
        let mut info = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                size: std::mem::size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32,
                adapterId: adapter_id,
                id: target_id,
            },
            ..Default::default()
        };
        let rc = unsafe {
            DisplayConfigGetDeviceInfo((&raw mut info).cast::<DISPLAYCONFIG_DEVICE_INFO_HEADER>())
        };
        if rc == ERROR_SUCCESS.0 as i32 {
            let raw_flags = unsafe { info.Anonymous.value };
            Some(decode_advanced_color_flags(raw_flags))
        } else {
            None
        }
    }

    /// Queries Windows SDR content white level in nits (`80..=480`) via CCD
    /// `DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL`.
    pub fn get_sdr_white_level_nits_win32(device_name: &str) -> Option<f32> {
        let (adapter_id, target_id) = find_ccd_target_for_device(device_name)?;
        let mut pkt = DISPLAYCONFIG_SDR_WHITE_LEVEL {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                size: std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                adapterId: adapter_id,
                id: target_id,
            },
            SDRWhiteLevel: 0,
        };
        let rc = unsafe {
            DisplayConfigGetDeviceInfo((&raw mut pkt).cast::<DISPLAYCONFIG_DEVICE_INFO_HEADER>())
        };
        if rc == ERROR_SUCCESS.0 as i32 && pkt.SDRWhiteLevel > 0 {
            Some(decode_ccd_sdr_white_level_nits(pkt.SDRWhiteLevel))
        } else {
            None
        }
    }

    /// Toggles Windows Advanced Color (HDR) on `device_name` via CCD
    /// `DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE` and polls
    /// `DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO` (bounded 400ms) to verify live
    /// end-state.
    pub fn set_advanced_color_state_verified_win32(device_name: &str, enable: bool) -> bool {
        let Some(current) = get_advanced_color_info_win32(device_name) else {
            return false;
        };
        if current.enabled == enable {
            return true;
        }
        if enable && !current.can_enable_hdr() {
            return false;
        }
        let Some((adapter_id, target_id)) = find_ccd_target_for_device(device_name) else {
            return false;
        };
        let pkt = DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE,
                size: std::mem::size_of::<DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE>() as u32,
                adapterId: adapter_id,
                id: target_id,
            },
            Anonymous: DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE_0 {
                value: u32::from(enable),
            },
        };
        let rc = unsafe {
            DisplayConfigSetDeviceInfo((&raw const pkt).cast::<DISPLAYCONFIG_DEVICE_INFO_HEADER>())
        };
        if rc != ERROR_SUCCESS.0 as i32 {
            warn!(
                "DisplayConfigSetDeviceInfo(SET_ADVANCED_COLOR_STATE={enable}) failed for '{device_name}' (rc={rc})"
            );
            return false;
        }

        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(400);
        loop {
            if let Some(live) = get_advanced_color_info_win32(device_name)
                && live.enabled == enable
            {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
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

    fn base_clean_evidence(generation: u64) -> VddProbeEvidence {
        VddProbeEvidence {
            checked_generation: generation,
            adapter_scan_ok: true,
            registry_scan_ok: true,
            devnode_scan_ok: true,
            ..Default::default()
        }
    }

    fn mtt_virtual_monitor() -> MonitorDescriptor {
        MonitorDescriptor {
            device_name: r"\\.\DISPLAY3".to_string(),
            adapter_string: "Virtual Display Driver (MttVDD)".to_string(),
            is_primary: false,
            is_virtual: true,
            left: 1920,
            top: 0,
            width: 1920,
            height: 1080,
            scale: 1,
            refresh_hz: 60,
        }
    }

    #[test]
    fn vdd_health_table_covers_all_states_and_guards_false_classifications() {
        struct Case {
            name: &'static str,
            ev: VddProbeEvidence,
            expected_state: VddHealthState,
            expected_reason: VddReasonCode,
            expected_driver: VddDriverKind,
            expected_capture_ready: bool,
            expected_action: VddRecommendedAction,
        }

        let cases = vec![
            Case {
                name: "clean complete scan reports missing",
                ev: base_clean_evidence(1),
                expected_state: VddHealthState::Missing,
                expected_reason: VddReasonCode::NoDriverFound,
                expected_driver: VddDriverKind::None,
                expected_capture_ready: false,
                expected_action: VddRecommendedAction::InstallDriver,
            },
            Case {
                name: "online capture-ready monitor reports active",
                ev: VddProbeEvidence {
                    monitors: vec![physical_monitor(), mtt_virtual_monitor()],
                    capture_ready_devices: vec![r"\\.\DISPLAY3".to_string()],
                    adapter_drivers: vec![(VddDriverKind::MttVdd, "MttVDD".to_string())],
                    ..base_clean_evidence(2)
                },
                expected_state: VddHealthState::Active,
                expected_reason: VddReasonCode::VirtualMonitorReady,
                expected_driver: VddDriverKind::MttVdd,
                expected_capture_ready: true,
                expected_action: VddRecommendedAction::None,
            },
            Case {
                name: "online monitor failing capture readiness stays installed not active",
                ev: VddProbeEvidence {
                    monitors: vec![physical_monitor(), mtt_virtual_monitor()],
                    capture_ready_devices: Vec::new(),
                    ..base_clean_evidence(3)
                },
                expected_state: VddHealthState::Installed,
                expected_reason: VddReasonCode::VirtualMonitorNotReady,
                expected_driver: VddDriverKind::MttVdd,
                expected_capture_ready: false,
                expected_action: VddRecommendedAction::RetryProbe,
            },
            Case {
                name: "healthy detached adapter reports installed",
                ev: VddProbeEvidence {
                    monitors: vec![physical_monitor()],
                    adapter_drivers: vec![(VddDriverKind::MttVdd, "MttVDD".to_string())],
                    ..base_clean_evidence(4)
                },
                expected_state: VddHealthState::Installed,
                expected_reason: VddReasonCode::DriverInstalledDetached,
                expected_driver: VddDriverKind::MttVdd,
                expected_capture_ready: false,
                expected_action: VddRecommendedAction::AttachOrConnect,
            },
            Case {
                name: "devnode DN_NEED_RESTART reports need-reboot",
                ev: VddProbeEvidence {
                    devnodes: vec![VddDevnodeEvidence {
                        driver_kind: VddDriverKind::MttVdd,
                        needs_restart: true,
                        access_denied: false,
                        problem_code: None,
                        detail: "MttVDD".to_string(),
                    }],
                    ..base_clean_evidence(5)
                },
                expected_state: VddHealthState::NeedReboot,
                expected_reason: VddReasonCode::DevnodeNeedRestart,
                expected_driver: VddDriverKind::MttVdd,
                expected_capture_ready: false,
                expected_action: VddRecommendedAction::RebootWindows,
            },
            Case {
                name: "matching PendingFileRenameOperations reports need-reboot",
                ev: VddProbeEvidence {
                    adapter_drivers: vec![(VddDriverKind::MttVdd, "MttVDD".to_string())],
                    pending_reboot_files: vec![
                        r"\??\C:\Windows\System32\drivers\MttVDD.dll".into(),
                    ],
                    ..base_clean_evidence(6)
                },
                expected_state: VddHealthState::NeedReboot,
                expected_reason: VddReasonCode::DevnodeNeedRestart,
                expected_driver: VddDriverKind::MttVdd,
                expected_capture_ready: false,
                expected_action: VddRecommendedAction::RebootWindows,
            },
            Case {
                name: "registry ERROR_ACCESS_DENIED reports admin-required",
                ev: VddProbeEvidence {
                    registry_access_denied: true,
                    registry_scan_ok: false,
                    ..base_clean_evidence(7)
                },
                expected_state: VddHealthState::AdminRequired,
                expected_reason: VddReasonCode::AccessDenied,
                expected_driver: VddDriverKind::None,
                expected_capture_ready: false,
                expected_action: VddRecommendedAction::RequestAdminCheck,
            },
            Case {
                name: "devnode CR_ACCESS_DENIED reports admin-required",
                ev: VddProbeEvidence {
                    devnodes: vec![VddDevnodeEvidence {
                        driver_kind: VddDriverKind::SudoVda,
                        needs_restart: false,
                        access_denied: true,
                        problem_code: None,
                        detail: "SudoVDA".to_string(),
                    }],
                    ..base_clean_evidence(8)
                },
                expected_state: VddHealthState::AdminRequired,
                expected_reason: VddReasonCode::AccessDenied,
                expected_driver: VddDriverKind::SudoVda,
                expected_capture_ready: false,
                expected_action: VddRecommendedAction::RequestAdminCheck,
            },
            Case {
                name: "probe timeout stays unknown never missing or active",
                ev: VddProbeEvidence {
                    probe_timeout_ms: Some(5000),
                    ..base_clean_evidence(9)
                },
                expected_state: VddHealthState::Unknown,
                expected_reason: VddReasonCode::ProbeTimeout,
                expected_driver: VddDriverKind::None,
                expected_capture_ready: false,
                expected_action: VddRecommendedAction::RetryProbe,
            },
            Case {
                name: "probe error stays unknown never missing or active",
                ev: VddProbeEvidence {
                    probe_error: Some("enum_failed".to_string()),
                    ..base_clean_evidence(10)
                },
                expected_state: VddHealthState::Unknown,
                expected_reason: VddReasonCode::ProbeError,
                expected_driver: VddDriverKind::None,
                expected_capture_ready: false,
                expected_action: VddRecommendedAction::RetryProbe,
            },
            Case {
                name: "non-Windows unsupported platform stays unknown never missing",
                ev: VddProbeEvidence {
                    unsupported_platform: true,
                    ..Default::default()
                },
                expected_state: VddHealthState::Unknown,
                expected_reason: VddReasonCode::ProbeUnsupportedPlatform,
                expected_driver: VddDriverKind::None,
                expected_capture_ready: false,
                expected_action: VddRecommendedAction::None,
            },
            Case {
                name: "sudovda registry residue alone stays unknown never missing or active",
                ev: VddProbeEvidence {
                    sudovda_reg_key_present: true,
                    ..base_clean_evidence(11)
                },
                expected_state: VddHealthState::Unknown,
                expected_reason: VddReasonCode::DriverRegistryResidue,
                expected_driver: VddDriverKind::SudoVda,
                expected_capture_ready: false,
                expected_action: VddRecommendedAction::InstallDriver,
            },
            Case {
                name: "display class registry residue outside RDP stays unknown",
                ev: VddProbeEvidence {
                    registry_class_drivers: vec![(VddDriverKind::MttVdd, "0003:MttVDD".into())],
                    ..base_clean_evidence(12)
                },
                expected_state: VddHealthState::Unknown,
                expected_reason: VddReasonCode::DriverRegistryResidue,
                expected_driver: VddDriverKind::MttVdd,
                expected_capture_ready: false,
                expected_action: VddRecommendedAction::InstallDriver,
            },
            Case {
                name: "RDP hiding driver found in display class reports installed",
                ev: VddProbeEvidence {
                    is_rdp: true,
                    registry_class_drivers: vec![(VddDriverKind::MttVdd, "0003:MttVDD".into())],
                    ..base_clean_evidence(13)
                },
                expected_state: VddHealthState::Installed,
                expected_reason: VddReasonCode::DriverHiddenByRdp,
                expected_driver: VddDriverKind::MttVdd,
                expected_capture_ready: false,
                expected_action: VddRecommendedAction::DisconnectRdp,
            },
            Case {
                name: "RDP with incomplete scan reports unknown rdp_hides_topology",
                ev: VddProbeEvidence {
                    is_rdp: true,
                    adapter_scan_ok: false,
                    ..base_clean_evidence(14)
                },
                expected_state: VddHealthState::Unknown,
                expected_reason: VddReasonCode::RdpHidesTopology,
                expected_driver: VddDriverKind::None,
                expected_capture_ready: false,
                expected_action: VddRecommendedAction::DisconnectRdp,
            },
            Case {
                name: "devnode disabled problem stays unknown not missing",
                ev: VddProbeEvidence {
                    devnodes: vec![VddDevnodeEvidence {
                        driver_kind: VddDriverKind::MttVdd,
                        needs_restart: false,
                        access_denied: false,
                        problem_code: Some(22), // CM_PROB_DISABLED
                        detail: "MttVDD".to_string(),
                    }],
                    ..base_clean_evidence(15)
                },
                expected_state: VddHealthState::Unknown,
                expected_reason: VddReasonCode::DevnodeProblem,
                expected_driver: VddDriverKind::MttVdd,
                expected_capture_ready: false,
                expected_action: VddRecommendedAction::RequestAdminCheck,
            },
            Case {
                name: "multi-driver prefers actual online MTT over offline higher-priority SudoVDA",
                ev: VddProbeEvidence {
                    monitors: vec![physical_monitor(), mtt_virtual_monitor()],
                    capture_ready_devices: vec![r"\\.\DISPLAY3".to_string()],
                    adapter_drivers: vec![
                        (VddDriverKind::SudoVda, "SudoVDA".to_string()),
                        (VddDriverKind::MttVdd, "MttVDD".to_string()),
                    ],
                    sudovda_reg_key_present: true,
                    ..base_clean_evidence(16)
                },
                expected_state: VddHealthState::Active,
                expected_reason: VddReasonCode::VirtualMonitorReady,
                expected_driver: VddDriverKind::MttVdd,
                expected_capture_ready: true,
                expected_action: VddRecommendedAction::None,
            },
        ];

        for case in cases {
            let snap = evaluate_vdd_health(&case.ev);
            assert_eq!(snap.state, case.expected_state, "case: {}", case.name);
            assert_eq!(
                snap.reason_code, case.expected_reason,
                "case: {}",
                case.name
            );
            assert_eq!(
                snap.driver_kind, case.expected_driver,
                "case: {}",
                case.name
            );
            assert_eq!(
                snap.capture_ready, case.expected_capture_ready,
                "case: {}",
                case.name
            );
            assert_eq!(
                snap.recommended_action, case.expected_action,
                "case: {}",
                case.name
            );
            assert_eq!(
                snap.checked_generation, case.ev.checked_generation,
                "case: {}",
                case.name
            );
            assert!(
                !snap.evidence.is_empty(),
                "case needs evidence: {}",
                case.name
            );
        }

        // Verify multi-driver coexisting offline evidence is retained.
        let coex = evaluate_vdd_health(&VddProbeEvidence {
            monitors: vec![physical_monitor(), mtt_virtual_monitor()],
            capture_ready_devices: vec![r"\\.\DISPLAY3".to_string()],
            adapter_drivers: vec![
                (VddDriverKind::SudoVda, "SudoVDA".to_string()),
                (VddDriverKind::MttVdd, "MttVDD".to_string()),
            ],
            ..base_clean_evidence(20)
        });
        assert_eq!(coex.active_monitor.as_deref(), Some(r"\\.\DISPLAY3"));
        assert!(coex.evidence.iter().any(|e| e.contains("SudoVDA")));

        // Verify detach -> re-attach recovery transitions cleanly.
        let detached = evaluate_vdd_health(&VddProbeEvidence {
            monitors: vec![physical_monitor()],
            adapter_drivers: vec![(VddDriverKind::MttVdd, "MttVDD".to_string())],
            ..base_clean_evidence(21)
        });
        assert_eq!(detached.state, VddHealthState::Installed);
        assert_eq!(detached.active_monitor, None);
        let reattached = evaluate_vdd_health(&VddProbeEvidence {
            monitors: vec![physical_monitor(), mtt_virtual_monitor()],
            capture_ready_devices: vec![r"\\.\DISPLAY3".to_string()],
            adapter_drivers: vec![(VddDriverKind::MttVdd, "MttVDD".to_string())],
            ..base_clean_evidence(22)
        });
        assert_eq!(reattached.state, VddHealthState::Active);
        assert!(reattached.capture_ready);
    }

    #[test]
    fn vdd_probe_coordinator_retry_schedule_and_guide_url_contract() {
        let mut coord = VddProbeCoordinator::new();
        assert_eq!(coord.begin_probe(false), Some(1));
        assert!(coord.is_in_flight());
        // Duplicate click coalesced while probe is running.
        assert_eq!(coord.begin_probe(false), None);
        assert_eq!(coord.snapshot().state, VddHealthState::Checking);

        // Accepting generation 1 clears in-flight state.
        let s1 = evaluate_vdd_health(&base_clean_evidence(1));
        assert!(coord.apply_result(s1));
        assert!(!coord.is_in_flight());
        assert_eq!(coord.snapshot().state, VddHealthState::Missing);
        assert_eq!(
            coord.snapshot().recommended_guide_url(),
            "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases"
        );

        // Start generation 2; stale generation 1 result must be dropped.
        assert_eq!(coord.begin_probe(false), Some(2));
        let stale = evaluate_vdd_health(&VddProbeEvidence {
            monitors: vec![mtt_virtual_monitor()],
            capture_ready_devices: vec![r"\\.\DISPLAY3".to_string()],
            ..base_clean_evidence(1)
        });
        assert!(!coord.apply_result(stale));
        assert!(coord.is_in_flight());
        assert_eq!(coord.snapshot().state, VddHealthState::Checking);

        // Applying generation 2 succeeds.
        let s2 = evaluate_vdd_health(&VddProbeEvidence {
            adapter_drivers: vec![(VddDriverKind::SudoVda, "SudoVDA".to_string())],
            ..base_clean_evidence(2)
        });
        assert!(coord.apply_result(s2));
        assert_eq!(coord.snapshot().state, VddHealthState::Installed);
        // Existing SudoVDA installation keeps SudoVDA Releases link (no forced migration).
        assert_eq!(
            coord.snapshot().recommended_guide_url(),
            SUDOVDA_RELEASE_URL
        );

        // Retry schedule runs 0 -> 2000 -> 5000 -> 10000 -> stop.
        let mut sched = VddRetrySchedule::new();
        assert_eq!(sched.start(), Some(0));
        assert_eq!(sched.start(), None); // coalesced
        let missing = evaluate_vdd_health(&base_clean_evidence(3));
        assert_eq!(sched.on_probe_finished(&missing), Some(2_000));
        assert_eq!(sched.on_probe_finished(&missing), Some(5_000));
        assert_eq!(sched.on_probe_finished(&missing), Some(10_000));
        assert_eq!(sched.on_probe_finished(&missing), None);
        assert!(!sched.is_active());

        // Stops immediately upon success (installed/active) or reboot/admin required.
        let mut sched2 = VddRetrySchedule::new();
        assert_eq!(sched2.start(), Some(0));
        let installed = evaluate_vdd_health(&VddProbeEvidence {
            adapter_drivers: vec![(VddDriverKind::MttVdd, "MttVDD".to_string())],
            ..base_clean_evidence(4)
        });
        assert_eq!(sched2.on_probe_finished(&installed), None);
        assert!(!sched2.is_active());

        let mut sched3 = VddRetrySchedule::new();
        assert_eq!(sched3.start(), Some(0));
        let reboot = evaluate_vdd_health(&VddProbeEvidence {
            devnodes: vec![VddDevnodeEvidence {
                driver_kind: VddDriverKind::MttVdd,
                needs_restart: true,
                ..Default::default()
            }],
            ..base_clean_evidence(5)
        });
        assert_eq!(sched3.on_probe_finished(&reboot), None);

        // PendingFileRenameOperations filter ignores unrelated OS updates.
        let filtered = filter_vdd_pending_rename_entries(&[
            r"\??\C:\Windows\System32\drivers\unrelated.sys".to_string(),
            r"\??\C:\Windows\System32\drivers\MttVDD.dll".to_string(),
            r"\??\C:\Program Files\SudoVDA\sudovda.sys".to_string(),
        ]);
        assert_eq!(filtered.len(), 2);

        // Multi-SZ UTF-16 parser handles empty & multi-entry buffers.
        let multi: Vec<u16> = "ALPHA\0BETA\0\0".encode_utf16().collect();
        assert_eq!(parse_utf16_multi_sz(&multi), vec!["ALPHA", "BETA"]);

        // Serde kebab-case check for public contract consumed by VELA-WIN-HEALTH-03.
        assert_eq!(
            serde_json::to_string(&VddHealthState::NeedReboot).unwrap(),
            "\"need-reboot\""
        );
        assert_eq!(
            serde_json::to_string(&VddHealthState::AdminRequired).unwrap(),
            "\"admin-required\""
        );
    }

    #[test]
    fn hot_reconnect_lease_generation_handover_prevents_old_session_detach() {
        let mgr = VirtualDisplayManager::new();
        let gen1 = mgr.begin_session_lease_generation();
        assert!(gen1 >= 2);
        {
            let mut guard = mgr.state.lock().unwrap();
            guard.active_device = Some(r"\\.\DISPLAY2".to_string());
            guard.active_is_virtual = true;
            guard.active_lease = Some(DisplayLease {
                lease_id: "lease-test-1".to_string(),
                generation: gen1,
                owner_pid: std::process::id(),
                wts_session_id: Some(1),
                stable_device_id: "ccd:1:10".to_string(),
                device_name: r"\\.\DISPLAY2".to_string(),
                created_by_vela: true,
                auto_detach_allowed: true,
                pre_existing_virtual_devices: Vec::new(),
                original_snapshot: None,
                original_primary_device: None,
                original_monitor_positions: Vec::new(),
                pending_primary_restore: false,
                pending_hdr_restore: false,
                original_hdr_enabled: None,
                status: DisplayLeaseStatus::Active,
                pending_window_evacuation: true,
                pending_mode_restore: false,
                pending_dpi_restore: false,
                pending_detach: true,
                updated_unix_ms: 1,
            });
        }
        assert_eq!(
            mgr.owned_virtual_device_name().as_deref(),
            Some(r"\\.\DISPLAY2")
        );

        // Hot-reconnecting session bumps the lease generation before old session tears down.
        let gen2 = mgr.begin_session_lease_generation();
        assert_eq!(gen2, gen1 + 1);
        assert_eq!(mgr.active_lease().unwrap().generation, gen2);

        // Old session's teardown MUST skip reclaim/detach because generation moved forward.
        assert!(!mgr.restore_and_release_for_generation(gen1, true));
        assert_eq!(
            mgr.owned_virtual_device_name().as_deref(),
            Some(r"\\.\DISPLAY2")
        );
        assert!(mgr.active_lease().is_some());
    }

    #[test]
    fn vdd_unlocked_poll_does_not_freeze_op_lock_and_concurrent_queries_fail_fast() {
        use std::sync::{Arc, Barrier};
        use std::time::{Duration, Instant};

        let mgr = Arc::new(VirtualDisplayManager::new());
        let entered_poll = Arc::new(Barrier::new(2));

        let mgr_poll = Arc::clone(&mgr);
        let entered_bg = Arc::clone(&entered_poll);
        let poll_thread = std::thread::spawn(move || {
            let op_guard = mgr_poll.op_lock.lock().unwrap();
            let my_gen = mgr_poll.begin_op_generation();
            let _guard = VddOpInFlightGuard::enter(&mgr_poll.op_in_flight);

            let (_reacquired, matched) = mgr_poll.with_unlocked_poll(op_guard, || {
                entered_bg.wait();
                // Simulate a 400ms OS monitor settle wait that MUST abort early once superseded!
                poll_until_monitor_matches_mode_interruptible(
                    r"\\.\DISPLAY2",
                    2560,
                    1600,
                    Duration::from_millis(400),
                    Duration::from_millis(10),
                    Vec::new,
                    || mgr_poll.op_generation.load(Ordering::Acquire) != my_gen,
                )
            });
            (
                matched,
                mgr_poll.op_generation.load(Ordering::Acquire) != my_gen,
            )
        });

        // Wait until poll_thread has released `op_lock` and entered the 400ms poll sleep.
        entered_poll.wait();
        let t0 = Instant::now();

        // 1. `op_in_flight` is > 0 so concurrent non-blocking queries fail-fast in <10ms!
        assert!(mgr.is_operation_in_flight());
        assert!(mgr.retry_pending_recovery_on_display_change().is_none());
        assert_eq!(mgr.recover_orphaned_leases(), LeaseReclaimOutcome::Deferred);
        assert!(
            mgr.try_ensure_display(VirtualDisplaySpec::default())
                .is_none()
        );
        assert!(mgr.try_set_placement(DisplayPlacement::Right).is_none());
        assert!(
            t0.elapsed() < Duration::from_millis(50),
            "concurrent queries must fail-fast instead of blocking across poll sleep"
        );

        // 2. `op_lock` itself is NOT held during the poll sleep, so a superseding disconnect/restore
        //    acquires `op_lock` immediately and cancels the stale 400ms poll early!
        assert!(
            mgr.op_lock.try_lock().is_ok(),
            "op_lock must NOT be held across multi-hundred-ms poll_until_* sleeps"
        );
        let t_restore = Instant::now();
        let _ = mgr.restore_and_release();
        assert!(
            t_restore.elapsed() < Duration::from_millis(80),
            "superseding restore_and_release must not wait for 400ms poll sleep"
        );

        let (matched, was_superseded) = poll_thread.join().unwrap();
        assert!(matched.is_none());
        assert!(
            was_superseded,
            "stale poll must detect generation bump and exit early"
        );
        assert!(
            t0.elapsed() < Duration::from_millis(250),
            "superseded poll must exit well before 400ms timeout (took {:?})",
            t0.elapsed()
        );
        assert!(!mgr.is_operation_in_flight());
    }

    #[test]
    fn vdd_overlapping_unlocked_polls_refcount_op_in_flight_until_last_exits() {
        use std::sync::{Arc, Barrier};
        use std::time::Duration;

        let mgr = Arc::new(VirtualDisplayManager::new());
        let a_in_poll = Arc::new(Barrier::new(2));
        let b_in_poll = Arc::new(Barrier::new(2));
        let release_b = Arc::new(Barrier::new(2));

        // Thread A enters an unlocked poll (e.g. ensure_display settle wait).
        let mgr_a = Arc::clone(&mgr);
        let a_in_poll_bg = Arc::clone(&a_in_poll);
        let thread_a = std::thread::spawn(move || {
            let op_guard = mgr_a.op_lock.lock().unwrap();
            let my_gen = mgr_a.begin_op_generation();
            let _guard = VddOpInFlightGuard::enter(&mgr_a.op_in_flight);
            let (_reacquired, _) = mgr_a.with_unlocked_poll(op_guard, || {
                a_in_poll_bg.wait();
                poll_until_monitor_matches_mode_interruptible(
                    r"\\.\DISPLAY2",
                    2560,
                    1600,
                    Duration::from_millis(500),
                    Duration::from_millis(5),
                    Vec::new,
                    || mgr_a.op_generation.load(Ordering::Acquire) != my_gen,
                )
            });
            // Thread A now exits and drops its VddOpInFlightGuard while Thread B is still mid-poll!
            assert_ne!(mgr_a.op_generation.load(Ordering::Acquire), my_gen);
        });

        a_in_poll.wait();
        assert!(mgr.is_operation_in_flight());

        // Thread B supersedes Thread A (e.g. disconnect auto-detach), bumps `op_generation`,
        // acquires its own `VddOpInFlightGuard`, and enters its own unlocked poll.
        let mgr_b = Arc::clone(&mgr);
        let b_in_poll_bg = Arc::clone(&b_in_poll);
        let release_b_bg = Arc::clone(&release_b);
        let thread_b = std::thread::spawn(move || {
            let op_guard = mgr_b.op_lock.lock().unwrap();
            let _my_gen = mgr_b.begin_op_generation();
            let _guard = VddOpInFlightGuard::enter(&mgr_b.op_in_flight);
            let (_reacquired, ()) = mgr_b.with_unlocked_poll(op_guard, || {
                b_in_poll_bg.wait();
                release_b_bg.wait();
            });
        });

        // Wait until Thread B has released `op_lock` and is sleeping inside `with_unlocked_poll`.
        b_in_poll.wait();
        // Wait for Thread A to abort on generation change, re-acquire & release `op_lock`, and
        // DROP its `VddOpInFlightGuard` completely while Thread B is STILL mid-poll!
        thread_a.join().unwrap();

        // `op_lock` is free during Thread B's unlocked poll, yet refcounted `op_in_flight` MUST
        // stay > 0 so concurrent WM_DISPLAYCHANGE / recovery / try_* callers still fail-fast!
        assert!(mgr.op_lock.try_lock().is_ok());
        assert_eq!(mgr.op_in_flight.load(Ordering::Acquire), 1);
        assert!(mgr.is_operation_in_flight());
        assert!(mgr.retry_pending_recovery_on_display_change().is_none());
        assert_eq!(mgr.recover_orphaned_leases(), LeaseReclaimOutcome::Deferred);
        assert!(
            mgr.try_ensure_display(VirtualDisplaySpec::default())
                .is_none()
        );
        assert!(mgr.try_set_placement(DisplayPlacement::Left).is_none());

        // Let Thread B finish and drop the final guard -> `op_in_flight` returns to 0.
        release_b.wait();
        thread_b.join().unwrap();
        assert_eq!(mgr.op_in_flight.load(Ordering::Acquire), 0);
        assert!(!mgr.is_operation_in_flight());
    }

    #[test]
    fn no_vdd_preference_short_circuits_background_probes_and_retries() {
        assert_eq!(
            detect_installed_vdd_driver_if_enabled(false),
            VddDriverKind::None
        );
        assert!(collect_vdd_probe_evidence_if_enabled(7, false).is_none());

        let snap = probe_vdd_health_bounded_with_preference(
            7,
            std::time::Duration::from_millis(500),
            false,
        );
        assert_eq!(snap.driver_kind, VddDriverKind::None);
        assert_eq!(snap.state, VddHealthState::Unknown);
        assert_eq!(snap.reason_code, VddReasonCode::NoDriverFound);
        assert_eq!(snap.recommended_action, VddRecommendedAction::None);
        assert_eq!(snap.checked_generation, 7);
        assert!(!snap.capture_ready);
        assert!(snap.should_stop_retry());
        assert!(
            snap.evidence
                .iter()
                .any(|e| e == "vdd_probe_skipped:prefer_virtual_display=false")
        );
    }

    #[test]
    fn retina_16_10_hidpi_modes_match_exact_aspect_and_200pct_dpi() {
        let modes = vec![
            DisplayModeCandidate {
                width: 1920,
                height: 1080,
                refresh_hz: 60,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
            DisplayModeCandidate {
                width: 2560,
                height: 1440,
                refresh_hz: 120,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
            DisplayModeCandidate {
                width: 2560,
                height: 1600,
                refresh_hz: 120,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
            DisplayModeCandidate {
                width: 2880,
                height: 1800,
                refresh_hz: 120,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
            DisplayModeCandidate {
                width: 3200,
                height: 2000,
                refresh_hz: 120,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
            DisplayModeCandidate {
                width: 3840,
                height: 2160,
                refresh_hz: 120,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
            DisplayModeCandidate {
                width: 3840,
                height: 2400,
                refresh_hz: 60,
                orientation_raw: DMDO_DEFAULT_RAW,
            },
        ];

        for (w, h, hz) in [
            (2560u16, 1600u16, 120u16),
            (2880, 1800, 120),
            (3200, 2000, 120),
            (3840, 2400, 60),
        ] {
            assert_eq!(
                normalize_target_dimensions(w, h, Orientation::Landscape),
                (w, h),
                "16:10 Retina resolution {w}x{h} must not be clamped or distorted"
            );
            let best = choose_best_display_mode(&modes, w, h, hz).expect("matching 16:10 mode");
            assert_eq!((best.width, best.height), (w, h));
            assert_eq!(best.orientation_raw, DMDO_DEFAULT_RAW);
        }

        // When exact 2880x1800 is absent, 16:10 aspect ratio MUST beat closer 16:9 pixel count.
        let modes_without_2880: Vec<_> = modes
            .iter()
            .copied()
            .filter(|m| !(m.width == 2880 && m.height == 1800))
            .collect();
        let fallback = choose_best_display_mode(&modes_without_2880, 2880, 1800, 120)
            .expect("16:10 fallback mode");
        assert!(
            (fallback.width == 2560 && fallback.height == 1600)
                || (fallback.width == 3200 && fallback.height == 2000),
            "expected 16:10 fallback instead of distorted 16:9, got {}x{}",
            fallback.width,
            fallback.height
        );

        // scale = 2 (200% Retina DPI) must resolve to 200% rather than dropping to 150%
        // across all common Windows CCD recommended baselines (100%, 150%, 200%).
        for (min_rel, max_rel) in [(0, 4), (-2, 4), (-4, 2)] {
            let rel = compute_relative_dpi_scale_step(2, min_rel, max_rel);
            assert_eq!(
                ccd_relative_dpi_to_percent(min_rel, rel),
                200,
                "scale=2 must map to 200% DPI for CCD range ({min_rel}..={max_rel})"
            );
        }
    }

    #[test]
    fn plan_promote_monitor_to_primary_enforces_guardrails_and_shifts_all_monitors() {
        let phys_tv = MonitorDescriptor {
            device_name: r"\\.\DISPLAY1".into(),
            adapter_string: "4K 30Hz TV".into(),
            is_primary: true,
            is_virtual: false,
            left: 0,
            top: 0,
            width: 3840,
            height: 2160,
            scale: 2,
            refresh_hz: 30,
        };
        let phys_side = MonitorDescriptor {
            device_name: r"\\.\DISPLAY2".into(),
            adapter_string: "Side Monitor".into(),
            is_primary: false,
            is_virtual: false,
            left: -1920,
            top: 120,
            width: 1920,
            height: 1080,
            scale: 1,
            refresh_hz: 60,
        };
        let vdd_mon = MonitorDescriptor {
            device_name: r"\\.\DISPLAY6".into(),
            adapter_string: "SudoMaker Virtual Display".into(),
            is_primary: false,
            is_virtual: true,
            left: 3840,
            top: 2160,
            width: 2560,
            height: 1600,
            scale: 2,
            refresh_hz: 120,
        };

        // Guard rails:
        // 1. Single monitor -> None
        assert!(
            plan_promote_monitor_to_primary(std::slice::from_ref(&vdd_mon), r"\\.\DISPLAY6")
                .is_none()
        );
        // 2. Physical target -> None
        assert!(
            plan_promote_monitor_to_primary(&[phys_tv.clone(), vdd_mon.clone()], r"\\.\DISPLAY1")
                .is_none()
        );
        // 3. Unknown target -> None
        assert!(
            plan_promote_monitor_to_primary(&[phys_tv.clone(), vdd_mon.clone()], r"\\.\DISPLAY9")
                .is_none()
        );
        // 4. Already-primary virtual monitor -> None
        let mut already_primary_vdd = vdd_mon.clone();
        already_primary_vdd.is_primary = true;
        already_primary_vdd.left = 0;
        already_primary_vdd.top = 0;
        assert!(
            plan_promote_monitor_to_primary(
                &[already_primary_vdd, phys_side.clone()],
                r"\\.\DISPLAY6"
            )
            .is_none()
        );

        // Valid 3-monitor promotion: shifts every monitor by (-3840, -2160) so DISPLAY6 lands at (0, 0).
        let (orig_primary, saved, promoted) = plan_promote_monitor_to_primary(
            &[phys_tv.clone(), phys_side.clone(), vdd_mon.clone()],
            r"\\.\DISPLAY6",
        )
        .expect("promotion plan must succeed");

        assert_eq!(orig_primary, r"\\.\DISPLAY1");
        assert_eq!(
            saved,
            vec![
                SavedMonitorPosition {
                    device_name: r"\\.\DISPLAY1".into(),
                    pos_x: 0,
                    pos_y: 0,
                    is_primary: true,
                },
                SavedMonitorPosition {
                    device_name: r"\\.\DISPLAY2".into(),
                    pos_x: -1920,
                    pos_y: 120,
                    is_primary: false,
                },
                SavedMonitorPosition {
                    device_name: r"\\.\DISPLAY6".into(),
                    pos_x: 3840,
                    pos_y: 2160,
                    is_primary: false,
                },
            ]
        );
        assert_eq!(
            promoted,
            vec![
                SavedMonitorPosition {
                    device_name: r"\\.\DISPLAY6".into(),
                    pos_x: 0,
                    pos_y: 0,
                    is_primary: true,
                },
                SavedMonitorPosition {
                    device_name: r"\\.\DISPLAY1".into(),
                    pos_x: -3840,
                    pos_y: -2160,
                    is_primary: false,
                },
                SavedMonitorPosition {
                    device_name: r"\\.\DISPLAY2".into(),
                    pos_x: -5760,
                    pos_y: -2040,
                    is_primary: false,
                },
            ]
        );
    }

    #[test]
    fn plan_restore_original_primary_restores_saved_layout_and_shifts_newly_attached_monitors() {
        let saved = vec![
            SavedMonitorPosition {
                device_name: r"\\.\DISPLAY1".into(),
                pos_x: 0,
                pos_y: 0,
                is_primary: true,
            },
            SavedMonitorPosition {
                device_name: r"\\.\DISPLAY2".into(),
                pos_x: -1920,
                pos_y: 120,
                is_primary: false,
            },
            SavedMonitorPosition {
                device_name: r"\\.\DISPLAY6".into(),
                pos_x: 3840,
                pos_y: 2160,
                is_primary: false,
            },
        ];

        // While streaming: DISPLAY6 is primary at (0,0), DISPLAY1 is at (-3840,-2160),
        // DISPLAY2 was unplugged, and DISPLAY7 was newly hot-plugged at (2560, 0).
        let live_while_streaming = vec![
            MonitorDescriptor {
                device_name: r"\\.\DISPLAY6".into(),
                adapter_string: "SudoMaker Virtual Display".into(),
                is_primary: true,
                is_virtual: true,
                left: 0,
                top: 0,
                width: 2560,
                height: 1600,
                scale: 2,
                refresh_hz: 120,
            },
            MonitorDescriptor {
                device_name: r"\\.\DISPLAY1".into(),
                adapter_string: "4K 30Hz TV".into(),
                is_primary: false,
                is_virtual: false,
                left: -3840,
                top: -2160,
                width: 3840,
                height: 2160,
                scale: 2,
                refresh_hz: 30,
            },
            MonitorDescriptor {
                device_name: r"\\.\DISPLAY7".into(),
                adapter_string: "Hotplugged HDMI".into(),
                is_primary: false,
                is_virtual: false,
                left: 2560,
                top: 0,
                width: 1920,
                height: 1080,
                scale: 1,
                refresh_hz: 60,
            },
        ];

        let restored =
            plan_restore_original_primary(&live_while_streaming, r"\\.\DISPLAY1", &saved)
                .expect("restore plan must succeed when original primary is present");
        assert_eq!(
            restored,
            vec![
                SavedMonitorPosition {
                    device_name: r"\\.\DISPLAY1".into(),
                    pos_x: 0,
                    pos_y: 0,
                    is_primary: true,
                },
                SavedMonitorPosition {
                    device_name: r"\\.\DISPLAY6".into(),
                    pos_x: 3840,
                    pos_y: 2160,
                    is_primary: false,
                },
                // Newly attached DISPLAY7 shifted relative to DISPLAY1's current (-3840, -2160).
                SavedMonitorPosition {
                    device_name: r"\\.\DISPLAY7".into(),
                    pos_x: 6400,
                    pos_y: 2160,
                    is_primary: false,
                },
            ]
        );

        // Missing original primary returns None cleanly.
        assert!(
            plan_restore_original_primary(&live_while_streaming, r"\\.\DISPLAY99", &saved)
                .is_none()
        );
    }

    #[test]
    fn virtual_display_as_primary_toggle_defaults_false_and_poll_verifies_primary() {
        let mgr = VirtualDisplayManager::new();
        assert!(
            !mgr.virtual_display_as_primary(),
            "virtual_display_as_primary must default to false (opt-in)"
        );
        mgr.set_virtual_display_as_primary(true);
        assert!(mgr.virtual_display_as_primary());
        mgr.set_virtual_display_as_primary(false);
        assert!(!mgr.virtual_display_as_primary());

        let mut probes = 0usize;
        let found = poll_until_monitor_is_primary_interruptible(
            r"\\.\DISPLAY6",
            std::time::Duration::from_millis(200),
            std::time::Duration::from_millis(5),
            || {
                probes += 1;
                vec![MonitorDescriptor {
                    device_name: r"\\.\DISPLAY6".into(),
                    is_primary: probes >= 2,
                    is_virtual: true,
                    ..MonitorDescriptor::default()
                }]
            },
            || false,
        );
        assert!(found.is_some());
        assert_eq!(probes, 2);

        // Cancellation exits immediately without waiting.
        let cancelled = poll_until_monitor_is_primary_interruptible(
            r"\\.\DISPLAY6",
            std::time::Duration::from_secs(5),
            std::time::Duration::from_millis(5),
            Vec::new,
            || true,
        );
        assert!(cancelled.is_none());
    }

    #[test]
    fn ccd_advanced_color_flags_sdr_white_nits_and_auto_hdr_policy_are_strict_and_safe() {
        use crate::capture::VideoColorMode;

        // 1. Advanced Color bitfield decoding.
        let supported_off = decode_advanced_color_flags(0x01);
        assert!(supported_off.supported);
        assert!(!supported_off.enabled);
        assert!(supported_off.can_enable_hdr());

        let supported_on = decode_advanced_color_flags(0x03);
        assert!(supported_on.supported);
        assert!(supported_on.enabled);

        let force_disabled = decode_advanced_color_flags(0x09);
        assert!(force_disabled.supported);
        assert!(force_disabled.force_disabled);
        assert!(!force_disabled.can_enable_hdr());

        // 2. SDR white level decoding (1000 = 80 nits, 2500 = 200 nits, 6000 = 480 nits, 0 -> default 200).
        assert!((decode_ccd_sdr_white_level_nits(0) - 200.0).abs() < 1e-4);
        assert!((decode_ccd_sdr_white_level_nits(1000) - 80.0).abs() < 1e-4);
        assert!((decode_ccd_sdr_white_level_nits(3000) - 240.0).abs() < 1e-4);
        assert!((decode_ccd_sdr_white_level_nits(6000) - 480.0).abs() < 1e-4);
        assert!((decode_ccd_sdr_white_level_nits(9999) - 480.0).abs() < 1e-4);

        // 3. Policy MUST NEVER auto-toggle physical monitors!
        assert_eq!(
            evaluate_virtual_display_hdr_policy(
                false,
                true,
                VideoColorMode::Auto,
                true,
                false,
                false,
                None
            ),
            VirtualDisplayHdrAction::NoOp
        );

        // 4. Virtual display + HDR PQ client + Auto/10bit_420 + supports HDR + currently off -> Enable.
        assert_eq!(
            evaluate_virtual_display_hdr_policy(
                true,
                true,
                VideoColorMode::Auto,
                true,
                false,
                false,
                None
            ),
            VirtualDisplayHdrAction::EnableAndTrackRestore
        );
        assert_eq!(
            evaluate_virtual_display_hdr_policy(
                true,
                true,
                VideoColorMode::Hdr10Bit420,
                true,
                false,
                false,
                None
            ),
            VirtualDisplayHdrAction::EnableAndTrackRestore
        );

        // 5. Already HDR on virtual display -> NoOp (never overwrites user's pre-existing HDR!).
        assert_eq!(
            evaluate_virtual_display_hdr_policy(
                true,
                true,
                VideoColorMode::Auto,
                true,
                true,
                false,
                None
            ),
            VirtualDisplayHdrAction::NoOp
        );

        // 6. Client switches to Sdr8Bit420/Chroma444 or non-HDR client connects while Vela holds HDR lease -> RestoreOriginal(false).
        assert_eq!(
            evaluate_virtual_display_hdr_policy(
                true,
                true,
                VideoColorMode::Sdr8Bit420,
                true,
                true,
                true,
                Some(false)
            ),
            VirtualDisplayHdrAction::RestoreOriginal(false)
        );
        assert_eq!(
            evaluate_virtual_display_hdr_policy(
                true,
                true,
                VideoColorMode::Chroma444,
                true,
                false,
                false,
                None
            ),
            VirtualDisplayHdrAction::NoOp
        );
        assert_eq!(
            evaluate_virtual_display_hdr_policy(
                true,
                true,
                VideoColorMode::Chroma444,
                true,
                true,
                true,
                Some(false)
            ),
            VirtualDisplayHdrAction::RestoreOriginal(false)
        );
        assert_eq!(
            evaluate_virtual_display_hdr_policy(
                true,
                false,
                VideoColorMode::Auto,
                true,
                true,
                true,
                Some(false)
            ),
            VirtualDisplayHdrAction::RestoreOriginal(false)
        );
    }

    #[test]
    fn reconcile_virtual_display_hdr_persists_write_before_mutate_and_restores_on_sdr_switch() {
        use crate::capture::VideoColorMode;
        use std::cell::Cell;

        let dir = std::env::temp_dir().join(format!(
            "vela-vdd-hdr-lease-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let lease_path = dir.join("vdd-display-lease.json");

        let mgr = VirtualDisplayManager::new();
        {
            let mut g = mgr.state.lock().unwrap();
            g.active_device = Some(r"\\.\DISPLAY4".into());
            g.active_is_virtual = true;
            g.simulated_only = false;
        }

        let live_hdr = Cell::new(false);
        let saw_persisted_before_mutate = Cell::new(false);
        let lease_path_check = lease_path.clone();

        // 1. HDR10 PQ client enables Auto-HDR -> lease MUST be on disk BEFORE set_hdr runs!
        let changed = mgr.reconcile_virtual_display_hdr_at_with_ops(
            &lease_path,
            true,
            VideoColorMode::Auto,
            |_dev| {
                Some(AdvancedColorInfo {
                    supported: true,
                    enabled: live_hdr.get(),
                    wide_color_enforced: false,
                    force_disabled: false,
                })
            },
            |dev, enable| {
                assert_eq!(dev, r"\\.\DISPLAY4");
                assert!(enable);
                let disk = load_display_leases_from(&lease_path_check);
                let entry = disk
                    .get(r"\\.\DISPLAY4")
                    .expect("DisplayLease must be written BEFORE CCD HDR mutation");
                assert!(entry.pending_hdr_restore);
                assert_eq!(entry.original_hdr_enabled, Some(false));
                saw_persisted_before_mutate.set(true);
                live_hdr.set(true);
                true
            },
        );
        assert!(changed);
        assert!(saw_persisted_before_mutate.get());
        assert!(mgr.active_lease().unwrap().pending_hdr_restore);

        // 2. Switching to SDR client cleanly restores HDR -> false and clears pending_hdr_restore.
        let restored = mgr.reconcile_virtual_display_hdr_at_with_ops(
            &lease_path,
            false,
            VideoColorMode::Auto,
            |_dev| {
                Some(AdvancedColorInfo {
                    supported: true,
                    enabled: live_hdr.get(),
                    wide_color_enforced: false,
                    force_disabled: false,
                })
            },
            |_dev, enable| {
                assert!(!enable);
                live_hdr.set(false);
                true
            },
        );
        assert!(restored);
        assert!(!live_hdr.get());
        assert!(!mgr.active_lease().unwrap().pending_hdr_restore);
        assert_eq!(mgr.active_lease().unwrap().original_hdr_enabled, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preserved_primary_layout_dm_fields_keeps_active_4k_mode_and_guards_invalid_fields() {
        let full_wddm_fields = WIN32_DM_POSITION
            | WIN32_DM_PELSWIDTH
            | WIN32_DM_PELSHEIGHT
            | WIN32_DM_DISPLAYFREQUENCY
            | WIN32_DM_DISPLAYORIENTATION
            | WIN32_DM_BITSPERPEL;

        // Active 3840x2160@60Hz landscape (DMDO_DEFAULT = 0, 32bpp) preserves all mode fields + DM_POSITION.
        assert_eq!(
            preserved_primary_layout_dm_fields(full_wddm_fields, 3840, 2160, 60, 0, 32),
            full_wddm_fields
        );

        // Portrait DMDO_90 (1) preserves orientation even if driver omitted DM_DISPLAYORIENTATION in dmFields.
        assert_eq!(
            preserved_primary_layout_dm_fields(0, 2160, 3840, 120, 1, 32),
            full_wddm_fields
        );

        // Zero refresh / zero bpp / garbage orientation (>3) are omitted; valid geometry + position kept.
        assert_eq!(
            preserved_primary_layout_dm_fields(full_wddm_fields, 3840, 2160, 0, 99, 0),
            WIN32_DM_POSITION | WIN32_DM_PELSWIDTH | WIN32_DM_PELSHEIGHT
        );

        // Detached / 0x0 geometry NEVER sets DM_PELSWIDTH | DM_PELSHEIGHT (which would detach a monitor).
        assert_eq!(
            preserved_primary_layout_dm_fields(full_wddm_fields, 0, 0, 60, 0, 32),
            WIN32_DM_POSITION | WIN32_DM_DISPLAYFREQUENCY | WIN32_DM_BITSPERPEL
        );

        // Post-commit read-back detects 4K@60Hz -> 1080p@120Hz silent registry revert.
        assert!(primary_layout_mode_survived(3840, 2160, 60, 3840, 2160, 60));
        assert!(!primary_layout_mode_survived(
            3840, 2160, 60, 1920, 1080, 120
        ));
        assert!(!primary_layout_mode_survived(
            3840, 2160, 60, 3840, 2160, 30
        ));
        assert!(primary_layout_mode_survived(3840, 2160, 0, 3840, 2160, 60));
    }
}
