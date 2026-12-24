//! Single source of truth for Windows service, USB ADB bridge, and active transport-path health.
//!
//! Pure state reducers in this module compile and unit-test cross-platform with zero Win32,
//! subprocess, or filesystem I/O. UI threads consume cached [`SystemHealthSnapshot`] values only.

use crate::config::ServiceRuntimeState;
use serde::{Deserialize, Serialize};

/// Heartbeat interval emitted by `VelaHostService --session-agent` (5s).
pub const SERVICE_HEARTBEAT_INTERVAL_MS: u64 = 5_000;

/// Companion UI background probe interval (2s).
pub const COMPANION_POLL_INTERVAL_MS: u64 = 2_000;

/// Maximum acceptable age of a service heartbeat snapshot before degrading (15s TTL).
pub const SERVICE_STATE_TTL_MS: u64 = 15_000;

/// Current `ServiceRuntimeState` schema version required for `ServiceReady`.
pub const SERVICE_STATE_SCHEMA_VERSION: u32 = 2;

/// Official Android SDK Platform-Tools download page (exact allow-listed external URL).
pub const ADB_PLATFORM_TOOLS_URL: &str =
    "https://developer.android.com/tools/releases/platform-tools";

/// Maximum UTF-16 code units allowed in Win32 `NOTIFYICONDATAW.szTip` (excluding trailing NUL).
pub const TRAY_TOOLTIP_MAX_UTF16_UNITS: usize = 127;

/// Least-privilege SCM query result for `VelaHostService`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScmServiceStatus {
    Running,
    StartPending,
    StopPending,
    Stopped,
    Paused,
    NotInstalled,
    AccessDenied,
    QueryError,
    #[default]
    Unsupported,
}

/// Unified Windows service health state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceHealthState {
    ServiceReady,
    DesktopMode,
    Starting,
    Stopped,
    NotInstalled,
    AccessDenied,
    Stale,
    SessionMismatch,
    UpgradeRequired,
    #[default]
    Unknown,
}

/// Machine-readable reason code explaining the current [`ServiceHealthState`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceHealthReason {
    Ready,
    DesktopHostRunning,
    ServiceNotInstalled,
    ServiceStopped,
    ServiceStarting,
    ServiceStopping,
    ServicePaused,
    ScmAccessDenied,
    ScmQueryFailed,
    HeartbeatMissing,
    HeartbeatExpired,
    HeartbeatFutureTimestamp,
    HeartbeatLegacySchema,
    HeartbeatParseError,
    SessionMismatch,
    ServiceInstanceMismatch,
    AgentInstanceMismatch,
    ListenerNotBound,
    AcceptLoopStopped,
    VersionMismatch,
    BuildMismatch,
    VersionMissing,
    #[default]
    UnsupportedPlatform,
}

/// Layered USB ADB & transport path health state.
///
/// Mapping verification, `is_loopback()`, and `connected == true` NEVER independently yield
/// [`UsbHealthState::WiredStreaming`]; only live USB bridge provenance + completed `Hello` +
/// valid protocol data establish wired streaming.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UsbHealthState {
    MissingTool,
    #[default]
    NoDevice,
    Unauthorized,
    Offline,
    MappingPending,
    MappingVerified,
    BridgeReady,
    Handshake,
    WiredStreaming,
    Disconnected,
    Network,
    PathUnconfirmed,
}

/// Coarse session transport kind carried across status snapshots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionTransportKind {
    #[default]
    None,
    UsbBridge,
    DirectUdp,
    P2p,
}

impl SessionTransportKind {
    pub fn as_wire(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::UsbBridge => "usb_bridge",
            Self::DirectUdp => "direct_udp",
            Self::P2p => "p2p",
        }
    }

    pub fn from_wire(raw: &str) -> Self {
        match raw.trim() {
            "usb_bridge" => Self::UsbBridge,
            "direct_udp" => Self::DirectUdp,
            "p2p" => Self::P2p,
            _ => Self::None,
        }
    }
}

/// Raw read-only inputs for [`evaluate_service_health`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceRuntimeEvidence {
    pub is_desktop_host: bool,
    pub is_self_system_agent: bool,
    pub is_companion_mode: bool,
    pub scm_status: ScmServiceStatus,
    pub expected_service_instance_id: Option<String>,
    pub expected_agent_pid: Option<u32>,
    pub current_session_id: Option<u32>,
    pub desktop_version: String,
    pub desktop_build: String,
    pub now_unix_ms: u64,
    pub max_age_ms: u64,
    pub local_listener_port: Option<u16>,
    pub local_accept_loop_alive: Option<bool>,
    pub state_parse_error: bool,
    pub service_state: Option<ServiceRuntimeState>,
}

/// Privacy-safe evaluated Windows service health snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceHealthSnapshot {
    pub state: ServiceHealthState,
    pub reason: ServiceHealthReason,
    pub scm_status: ScmServiceStatus,
    /// Derived strictly from `state == ServiceHealthState::ServiceReady`.
    pub service_mode_active: bool,
    /// True only when pairing identity / QR / active session fields are trustworthy to display/copy.
    pub identity_trusted: bool,
    pub listener_bound: bool,
    pub accept_loop_alive: bool,
    pub session_matched: bool,
    pub instance_matched: bool,
    pub version_matched: bool,
    pub heartbeat_age_ms: Option<u64>,
    /// Concise non-secret diagnostic tags (never tokens, keys, serials, or full IPs).
    pub evidence: Vec<String>,
}

impl ServiceHealthSnapshot {
    pub fn can_repair(&self) -> bool {
        !self.identity_trusted
            && match self.state {
                ServiceHealthState::Stopped => matches!(
                    self.reason,
                    ServiceHealthReason::ServiceStopped | ServiceHealthReason::ServicePaused
                ),
                ServiceHealthState::AccessDenied
                | ServiceHealthState::UpgradeRequired
                | ServiceHealthState::SessionMismatch => true,
                _ => false,
            }
    }

    pub fn is_service_ready(&self) -> bool {
        self.state == ServiceHealthState::ServiceReady
    }
}

/// Raw evidence collected by the interactive-user USB ADB watcher.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsbWatcherEvidence {
    pub tool_available: bool,
    pub skipped_as_system: bool,
    pub ready_device_count: usize,
    pub unauthorized_device_count: usize,
    pub offline_device_count: usize,
    /// True strictly when `reverse --list` AFTER `reverse` verified exact `tcp:<bridge_port>`.
    pub mapping_verified: bool,
    pub mapping_pending: bool,
    pub bridge_listener_ready: bool,
    pub quic_udp_port: u16,
    pub bridge_tcp_port: u16,
    /// Redacted short suffix only (never full device serial).
    pub redacted_device_hint: Option<String>,
    pub last_error_code: Option<String>,
    pub recently_disconnected: bool,
    pub checked_generation: u64,
}

/// Raw live session path evidence for [`evaluate_usb_health`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionPathEvidence {
    pub connected: bool,
    pub transport_kind: SessionTransportKind,
    /// Proven server-side `UsbBridgeServer` provenance (never `is_loopback()`).
    pub from_usb_bridge: bool,
    pub hello_completed: bool,
    pub protocol_data_seen: bool,
}

/// Privacy-safe evaluated USB ADB & active transport path health snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbHealthSnapshot {
    pub state: UsbHealthState,
    pub reason_code: String,
    pub tool_available: bool,
    pub mapping_verified: bool,
    pub bridge_listener_ready: bool,
    pub quic_udp_port: u16,
    pub bridge_tcp_port: u16,
    pub ready_device_count: usize,
    pub unauthorized_device_count: usize,
    pub offline_device_count: usize,
    pub redacted_device_hint: Option<String>,
    pub guide_url: String,
    pub checked_generation: u64,
    pub evidence: Vec<String>,
}

/// Combined single-source-of-truth health snapshot pushed to UI and tray.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemHealthSnapshot {
    pub service: ServiceHealthSnapshot,
    pub usb: UsbHealthSnapshot,
}

/// Redacts a USB device serial to at most its trailing 4 characters so logs, UI, and tray never
/// leak full hardware serial numbers.
pub fn redact_device_serial(serial: &str) -> String {
    let trimmed = serial.trim();
    if trimmed.is_empty() {
        return "***".to_string();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 4 {
        return "***".to_string();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("…{tail}")
}

/// Truncates `text` to at most `max_units` UTF-16 code units without splitting any surrogate pair.
pub fn truncate_utf16_no_split_surrogate(text: &str, max_units: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let units = ch.len_utf16();
        if used + units > max_units {
            break;
        }
        out.push(ch);
        used += units;
    }
    out
}

/// Pure reducer evaluating Windows service health from live SCM, session, listener, instance,
/// and version evidence. `service_mode_active` is derived strictly from `ServiceReady`.
pub fn evaluate_service_health(ev: &ServiceRuntimeEvidence) -> ServiceHealthSnapshot {
    let mut evidence = Vec::new();
    let max_age_ms = if ev.max_age_ms == 0 {
        SERVICE_STATE_TTL_MS
    } else {
        ev.max_age_ms
    };

    if ev.is_companion_mode {
        evidence.push(format!("scm={:?}", ev.scm_status).to_ascii_lowercase());
        match ev.scm_status {
            ScmServiceStatus::NotInstalled => {
                return ServiceHealthSnapshot {
                    state: ServiceHealthState::NotInstalled,
                    reason: ServiceHealthReason::ServiceNotInstalled,
                    scm_status: ev.scm_status,
                    evidence,
                    ..Default::default()
                };
            }
            ScmServiceStatus::Stopped => {
                return ServiceHealthSnapshot {
                    state: ServiceHealthState::Stopped,
                    reason: ServiceHealthReason::ServiceStopped,
                    scm_status: ev.scm_status,
                    evidence,
                    ..Default::default()
                };
            }
            ScmServiceStatus::StopPending => {
                return ServiceHealthSnapshot {
                    state: ServiceHealthState::Stopped,
                    reason: ServiceHealthReason::ServiceStopping,
                    scm_status: ev.scm_status,
                    evidence,
                    ..Default::default()
                };
            }
            ScmServiceStatus::StartPending => {
                return ServiceHealthSnapshot {
                    state: ServiceHealthState::Starting,
                    reason: ServiceHealthReason::ServiceStarting,
                    scm_status: ev.scm_status,
                    evidence,
                    ..Default::default()
                };
            }
            ScmServiceStatus::Paused => {
                return ServiceHealthSnapshot {
                    state: ServiceHealthState::Stopped,
                    reason: ServiceHealthReason::ServicePaused,
                    scm_status: ev.scm_status,
                    evidence,
                    ..Default::default()
                };
            }
            ScmServiceStatus::AccessDenied => {
                return ServiceHealthSnapshot {
                    state: ServiceHealthState::AccessDenied,
                    reason: ServiceHealthReason::ScmAccessDenied,
                    scm_status: ev.scm_status,
                    evidence,
                    ..Default::default()
                };
            }
            ScmServiceStatus::QueryError => {
                return ServiceHealthSnapshot {
                    state: ServiceHealthState::Unknown,
                    reason: ServiceHealthReason::ScmQueryFailed,
                    scm_status: ev.scm_status,
                    evidence,
                    ..Default::default()
                };
            }
            ScmServiceStatus::Unsupported => {
                return ServiceHealthSnapshot {
                    state: ServiceHealthState::Unknown,
                    reason: ServiceHealthReason::UnsupportedPlatform,
                    scm_status: ev.scm_status,
                    evidence,
                    ..Default::default()
                };
            }
            ScmServiceStatus::Running => {}
        }

        let Some(ref svc) = ev.service_state else {
            let reason = if ev.state_parse_error {
                ServiceHealthReason::HeartbeatParseError
            } else {
                ServiceHealthReason::HeartbeatMissing
            };
            evidence.push(if ev.state_parse_error {
                "hb=parse_error".to_string()
            } else {
                "hb=missing".to_string()
            });
            return ServiceHealthSnapshot {
                state: ServiceHealthState::Stale,
                reason,
                scm_status: ev.scm_status,
                evidence,
                ..Default::default()
            };
        };

        if svc.updated_unix_ms == 0 {
            evidence.push("hb=missing_ts".to_string());
            return ServiceHealthSnapshot {
                state: ServiceHealthState::Stale,
                reason: ServiceHealthReason::HeartbeatMissing,
                scm_status: ev.scm_status,
                evidence,
                ..Default::default()
            };
        }

        if svc.updated_unix_ms > ev.now_unix_ms {
            evidence.push("hb=future_ts".to_string());
            return ServiceHealthSnapshot {
                state: ServiceHealthState::Stale,
                reason: ServiceHealthReason::HeartbeatFutureTimestamp,
                scm_status: ev.scm_status,
                evidence,
                ..Default::default()
            };
        }

        let age_ms = ev.now_unix_ms - svc.updated_unix_ms;
        evidence.push(format!("hb_age_ms={age_ms}"));
        if age_ms > max_age_ms {
            return ServiceHealthSnapshot {
                state: ServiceHealthState::Stale,
                reason: ServiceHealthReason::HeartbeatExpired,
                scm_status: ev.scm_status,
                heartbeat_age_ms: Some(age_ms),
                evidence,
                ..Default::default()
            };
        }

        if svc.schema_version < SERVICE_STATE_SCHEMA_VERSION {
            evidence.push(format!("schema={}", svc.schema_version));
            return ServiceHealthSnapshot {
                state: ServiceHealthState::UpgradeRequired,
                reason: ServiceHealthReason::HeartbeatLegacySchema,
                scm_status: ev.scm_status,
                heartbeat_age_ms: Some(age_ms),
                evidence,
                ..Default::default()
            };
        }

        // Desktop / Service / Agent version & build consistency check (never forge missing fields).
        let desk_ver = ev.desktop_version.trim();
        let desk_build = ev.desktop_build.trim();
        let agent_ver = svc.app_version.trim();
        let agent_build = svc.app_build.trim();
        let svc_ver = svc.service_version.trim();
        let svc_build = svc.service_build.trim();

        if desk_ver.is_empty()
            || desk_build.is_empty()
            || agent_ver.is_empty()
            || agent_build.is_empty()
            || svc_ver.is_empty()
            || svc_build.is_empty()
        {
            evidence.push("ver=missing".to_string());
            return ServiceHealthSnapshot {
                state: ServiceHealthState::UpgradeRequired,
                reason: ServiceHealthReason::VersionMissing,
                scm_status: ev.scm_status,
                heartbeat_age_ms: Some(age_ms),
                evidence,
                ..Default::default()
            };
        }
        if agent_ver != desk_ver || svc_ver != desk_ver {
            evidence.push("ver=mismatch".to_string());
            return ServiceHealthSnapshot {
                state: ServiceHealthState::UpgradeRequired,
                reason: ServiceHealthReason::VersionMismatch,
                scm_status: ev.scm_status,
                heartbeat_age_ms: Some(age_ms),
                evidence,
                ..Default::default()
            };
        }
        if agent_build != desk_build || svc_build != desk_build {
            evidence.push("build=mismatch".to_string());
            return ServiceHealthSnapshot {
                state: ServiceHealthState::UpgradeRequired,
                reason: ServiceHealthReason::BuildMismatch,
                scm_status: ev.scm_status,
                heartbeat_age_ms: Some(age_ms),
                evidence,
                ..Default::default()
            };
        }
        evidence.push("ver=match".to_string());

        // Interactive session match check.
        let session_matched = match (ev.current_session_id, svc.session_id) {
            (Some(cur), Some(agent_sid)) => cur == agent_sid,
            _ => false,
        };
        evidence.push(format!("session_match={session_matched}"));
        if !session_matched {
            return ServiceHealthSnapshot {
                state: ServiceHealthState::SessionMismatch,
                reason: ServiceHealthReason::SessionMismatch,
                scm_status: ev.scm_status,
                version_matched: true,
                heartbeat_age_ms: Some(age_ms),
                evidence,
                ..Default::default()
            };
        }

        // Service / Agent instance match check.
        let expected_svc_inst = ev
            .expected_service_instance_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let actual_svc_inst = svc.service_instance_id.trim();
        let actual_agent_inst = svc.agent_instance_id.trim();
        let svc_inst_ok = match expected_svc_inst {
            Some(expected) => !actual_svc_inst.is_empty() && actual_svc_inst == expected,
            None => false,
        };
        if !svc_inst_ok {
            evidence.push("svc_instance_match=false".to_string());
            return ServiceHealthSnapshot {
                state: ServiceHealthState::SessionMismatch,
                reason: ServiceHealthReason::ServiceInstanceMismatch,
                scm_status: ev.scm_status,
                version_matched: true,
                session_matched: true,
                heartbeat_age_ms: Some(age_ms),
                evidence,
                ..Default::default()
            };
        }
        let agent_inst_ok = !actual_agent_inst.is_empty()
            && ev.expected_agent_pid.is_some()
            && ev.expected_agent_pid == svc.agent_pid;
        if !agent_inst_ok {
            evidence.push("agent_instance_match=false".to_string());
            return ServiceHealthSnapshot {
                state: ServiceHealthState::SessionMismatch,
                reason: ServiceHealthReason::AgentInstanceMismatch,
                scm_status: ev.scm_status,
                version_matched: true,
                session_matched: true,
                heartbeat_age_ms: Some(age_ms),
                evidence,
                ..Default::default()
            };
        }
        evidence.push("instance_match=true".to_string());

        // Real QUIC UDP listener & accept loop liveness check.
        let listener_bound = svc.listener_bound == Some(true)
            && svc.listener_port.is_some_and(|p| p > 0)
            && svc.port > 0;
        evidence.push(format!("listener={listener_bound}"));
        if !listener_bound {
            return ServiceHealthSnapshot {
                state: ServiceHealthState::Stale,
                reason: ServiceHealthReason::ListenerNotBound,
                scm_status: ev.scm_status,
                version_matched: true,
                session_matched: true,
                instance_matched: true,
                heartbeat_age_ms: Some(age_ms),
                evidence,
                ..Default::default()
            };
        }

        let accept_loop_alive = svc.accept_loop_alive == Some(true);
        evidence.push(format!("accept_loop={accept_loop_alive}"));
        if !accept_loop_alive {
            return ServiceHealthSnapshot {
                state: ServiceHealthState::Stale,
                reason: ServiceHealthReason::AcceptLoopStopped,
                scm_status: ev.scm_status,
                listener_bound: true,
                version_matched: true,
                session_matched: true,
                instance_matched: true,
                heartbeat_age_ms: Some(age_ms),
                evidence,
                ..Default::default()
            };
        }

        return ServiceHealthSnapshot {
            state: ServiceHealthState::ServiceReady,
            reason: ServiceHealthReason::Ready,
            scm_status: ev.scm_status,
            service_mode_active: true,
            identity_trusted: true,
            listener_bound: true,
            accept_loop_alive: true,
            session_matched: true,
            instance_matched: true,
            version_matched: true,
            heartbeat_age_ms: Some(age_ms),
            evidence,
        };
    }

    // Standalone host or LocalSystem session agent evaluating its own live listener.
    let listener_bound = ev.local_listener_port.is_some_and(|p| p > 0);
    let accept_loop_alive = ev.local_accept_loop_alive == Some(true);
    evidence.push(format!("listener={listener_bound}"));
    evidence.push(format!("accept_loop={accept_loop_alive}"));

    if ev.is_self_system_agent {
        if ev.scm_status != ScmServiceStatus::Running {
            evidence.push(format!("scm={:?}", ev.scm_status).to_ascii_lowercase());
            return ServiceHealthSnapshot {
                state: if ev.scm_status == ScmServiceStatus::Stopped {
                    ServiceHealthState::Stopped
                } else {
                    ServiceHealthState::Unknown
                },
                reason: ServiceHealthReason::ServiceStopped,
                scm_status: ev.scm_status,
                listener_bound,
                accept_loop_alive,
                evidence,
                ..Default::default()
            };
        }
        if !listener_bound {
            return ServiceHealthSnapshot {
                state: ServiceHealthState::Stale,
                reason: ServiceHealthReason::ListenerNotBound,
                scm_status: ev.scm_status,
                identity_trusted: false,
                evidence,
                ..Default::default()
            };
        }
        if !accept_loop_alive {
            return ServiceHealthSnapshot {
                state: ServiceHealthState::Stale,
                reason: ServiceHealthReason::AcceptLoopStopped,
                scm_status: ev.scm_status,
                listener_bound: true,
                evidence,
                ..Default::default()
            };
        }
        return ServiceHealthSnapshot {
            state: ServiceHealthState::ServiceReady,
            reason: ServiceHealthReason::Ready,
            scm_status: ev.scm_status,
            service_mode_active: true,
            identity_trusted: true,
            listener_bound: true,
            accept_loop_alive: true,
            session_matched: true,
            instance_matched: true,
            version_matched: true,
            heartbeat_age_ms: Some(0),
            evidence,
        };
    }

    if ev.is_desktop_host {
        if !listener_bound {
            return ServiceHealthSnapshot {
                state: ServiceHealthState::Stale,
                reason: ServiceHealthReason::ListenerNotBound,
                scm_status: ev.scm_status,
                evidence,
                ..Default::default()
            };
        }
        if !accept_loop_alive {
            return ServiceHealthSnapshot {
                state: ServiceHealthState::Stale,
                reason: ServiceHealthReason::AcceptLoopStopped,
                scm_status: ev.scm_status,
                listener_bound: true,
                evidence,
                ..Default::default()
            };
        }
        return ServiceHealthSnapshot {
            state: ServiceHealthState::DesktopMode,
            reason: ServiceHealthReason::DesktopHostRunning,
            scm_status: ev.scm_status,
            service_mode_active: false,
            identity_trusted: true,
            listener_bound: true,
            accept_loop_alive: true,
            session_matched: true,
            instance_matched: true,
            version_matched: true,
            heartbeat_age_ms: None,
            evidence,
        };
    }

    ServiceHealthSnapshot::default()
}

/// Pure reducer evaluating layered USB ADB & actual transport-path health.
///
/// Mapping verification, `is_loopback()`, or `connected == true` alone can NEVER emit
/// [`UsbHealthState::WiredStreaming`].
pub fn evaluate_usb_health(
    usb: &UsbWatcherEvidence,
    session: &SessionPathEvidence,
) -> UsbHealthSnapshot {
    let mut evidence = Vec::new();
    evidence.push(format!("tool={}", usb.tool_available));
    evidence.push(format!("mapping_verified={}", usb.mapping_verified));
    evidence.push(format!("bridge_ready={}", usb.bridge_listener_ready));
    evidence.push(format!(
        "ports=udp:{}/tcp:{}",
        usb.quic_udp_port, usb.bridge_tcp_port
    ));
    if usb.skipped_as_system {
        evidence.push("adb_owner=interactive_user_only".to_string());
    }
    if let Some(ref err) = usb.last_error_code {
        evidence.push(format!("last_err={err}"));
    }

    let (state, reason_code) = if session.connected {
        evidence.push(format!("transport={}", session.transport_kind.as_wire()));
        evidence.push(format!("usb_bridge={}", session.from_usb_bridge));
        evidence.push(format!("hello={}", session.hello_completed));
        evidence.push(format!("proto_data={}", session.protocol_data_seen));
        if session.from_usb_bridge {
            if session.hello_completed && session.protocol_data_seen {
                (UsbHealthState::WiredStreaming, "usb_wired_verified")
            } else if session.hello_completed {
                (UsbHealthState::PathUnconfirmed, "awaiting_protocol_data")
            } else {
                (UsbHealthState::Handshake, "usb_handshake_in_progress")
            }
        } else if matches!(
            session.transport_kind,
            SessionTransportKind::DirectUdp | SessionTransportKind::P2p
        ) {
            if session.hello_completed && session.protocol_data_seen {
                (UsbHealthState::Network, "network_streaming")
            } else {
                (UsbHealthState::PathUnconfirmed, "session_path_unconfirmed")
            }
        } else {
            (
                UsbHealthState::PathUnconfirmed,
                "missing_transport_provenance",
            )
        }
    } else if !usb.tool_available {
        (UsbHealthState::MissingTool, "adb_not_found")
    } else if usb.ready_device_count > 0 {
        if usb.mapping_verified && usb.bridge_listener_ready {
            (UsbHealthState::BridgeReady, "bridge_listening_idle")
        } else if usb.mapping_verified {
            (
                UsbHealthState::MappingVerified,
                "reverse_verified_bridge_unconfirmed",
            )
        } else if usb.mapping_pending {
            (UsbHealthState::MappingPending, "reverse_pending_verify")
        } else {
            (UsbHealthState::MappingPending, "reverse_missing")
        }
    } else if usb.unauthorized_device_count > 0 {
        (UsbHealthState::Unauthorized, "usb_unauthorized")
    } else if usb.offline_device_count > 0 {
        (UsbHealthState::Offline, "usb_offline")
    } else if usb.recently_disconnected {
        (UsbHealthState::Disconnected, "usb_unplugged")
    } else {
        (UsbHealthState::NoDevice, "no_usb_device")
    };

    UsbHealthSnapshot {
        state,
        reason_code: reason_code.to_string(),
        tool_available: usb.tool_available,
        mapping_verified: usb.mapping_verified,
        bridge_listener_ready: usb.bridge_listener_ready,
        quic_udp_port: usb.quic_udp_port,
        bridge_tcp_port: usb.bridge_tcp_port,
        ready_device_count: usb.ready_device_count,
        unauthorized_device_count: usb.unauthorized_device_count,
        offline_device_count: usb.offline_device_count,
        redacted_device_hint: usb.redacted_device_hint.clone(),
        guide_url: ADB_PLATFORM_TOOLS_URL.to_string(),
        checked_generation: usb.checked_generation,
        evidence,
    }
}

/// Formats a concise, privacy-safe single-line health summary for the tray menu and tooltip.
pub fn format_health_summary_line(health: &SystemHealthSnapshot, is_zh: bool) -> String {
    let svc_label = match health.service.state {
        ServiceHealthState::ServiceReady => {
            if is_zh {
                "后台服务就绪"
            } else {
                "Service Ready"
            }
        }
        ServiceHealthState::DesktopMode => {
            if is_zh {
                "桌面模式就绪"
            } else {
                "Desktop Mode Ready"
            }
        }
        ServiceHealthState::Starting => {
            if is_zh {
                "后台服务启动中"
            } else {
                "Service Starting"
            }
        }
        ServiceHealthState::Stopped => {
            if is_zh {
                "后台服务已停止"
            } else {
                "Service Stopped"
            }
        }
        ServiceHealthState::NotInstalled => {
            if is_zh {
                "后台服务未安装"
            } else {
                "Service Not Installed"
            }
        }
        ServiceHealthState::AccessDenied => {
            if is_zh {
                "服务状态受限"
            } else {
                "Service Access Denied"
            }
        }
        ServiceHealthState::Stale => {
            if is_zh {
                "后台服务失联"
            } else {
                "Service Stale"
            }
        }
        ServiceHealthState::SessionMismatch => {
            if is_zh {
                "服务会话不匹配"
            } else {
                "Session Mismatch"
            }
        }
        ServiceHealthState::UpgradeRequired => {
            if is_zh {
                "服务需升级/重启"
            } else {
                "Upgrade Required"
            }
        }
        ServiceHealthState::Unknown => {
            if is_zh {
                "服务状态未知"
            } else {
                "Service Unknown"
            }
        }
    };

    let usb_label = match health.usb.state {
        UsbHealthState::WiredStreaming => {
            if is_zh {
                "USB-C 有线传输"
            } else {
                "USB-C Wired"
            }
        }
        UsbHealthState::PathUnconfirmed => {
            if is_zh {
                "路径待确认"
            } else {
                "Path Unconfirmed"
            }
        }
        UsbHealthState::Handshake => {
            if is_zh {
                "USB 握手中"
            } else {
                "USB Handshake"
            }
        }
        UsbHealthState::BridgeReady => {
            if is_zh {
                "USB 桥接就绪"
            } else {
                "USB Bridge Ready"
            }
        }
        UsbHealthState::MappingVerified => {
            if is_zh {
                "USB 映射已核验"
            } else {
                "USB Mapped"
            }
        }
        UsbHealthState::MappingPending => {
            if is_zh {
                "USB 映射待确认"
            } else {
                "USB Mapping Pending"
            }
        }
        UsbHealthState::Unauthorized => {
            if is_zh {
                "USB 未授权调试"
            } else {
                "USB Unauthorized"
            }
        }
        UsbHealthState::Offline => {
            if is_zh {
                "USB 设备离线"
            } else {
                "USB Offline"
            }
        }
        UsbHealthState::Disconnected => {
            if is_zh {
                "USB 已断开"
            } else {
                "USB Disconnected"
            }
        }
        UsbHealthState::Network => {
            if is_zh {
                "网络直连/中继"
            } else {
                "Network Path"
            }
        }
        UsbHealthState::MissingTool => {
            if is_zh {
                "未检测到 ADB"
            } else {
                "ADB Missing"
            }
        }
        UsbHealthState::NoDevice => {
            if is_zh {
                "未连接 USB 设备"
            } else {
                "No USB Device"
            }
        }
    };

    format!("{svc_label} · {usb_label}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_service_state(now: u64) -> ServiceRuntimeState {
        ServiceRuntimeState {
            edition: crate::config::SERVICE_EDITION.into(),
            schema_version: SERVICE_STATE_SCHEMA_VERSION,
            app_version: "0.8.0".into(),
            app_build: "38".into(),
            service_version: "0.8.0".into(),
            service_build: "38".into(),
            session_id: Some(1),
            service_instance_id: "svc-100-1000".into(),
            agent_instance_id: "agent-1-200-1001".into(),
            agent_pid: Some(200),
            listener_bound: Some(true),
            listener_port: Some(47890),
            accept_loop_alive: Some(true),
            usb_bridge_port: Some(47891),
            transport_kind: Some("none".into()),
            hello_completed: Some(false),
            protocol_data_seen: Some(false),
            path_kind: None,
            transport_mode: None,
            loss_permille: None,
            actual_send_kbps: None,
            adaptation_reason: None,
            encode_width: None,
            encode_height: None,
            host_name: "WIN".into(),
            lan_ip: "192.168.1.2".into(),
            tailscale_ip: String::new(),
            port: 47890,
            fingerprint: "ab".repeat(32),
            p2p_endpoint_id: String::new(),
            pairing_token: Some("secret-token".into()),
            authorized_peer_count: 0,
            vdd_driver: "None (Mirror Mode)".into(),
            connected: false,
            client_name: String::new(),
            rtt_ms: 0,
            bitrate_kbps: 0,
            host_idle_secs: Some(120),
            updated_unix_ms: now.saturating_sub(2_000),
        }
    }

    fn base_companion_evidence(now: u64) -> ServiceRuntimeEvidence {
        ServiceRuntimeEvidence {
            is_companion_mode: true,
            scm_status: ScmServiceStatus::Running,
            expected_service_instance_id: Some("svc-100-1000".into()),
            expected_agent_pid: Some(200),
            current_session_id: Some(1),
            desktop_version: "0.8.0".into(),
            desktop_build: "38".into(),
            now_unix_ms: now,
            max_age_ms: SERVICE_STATE_TTL_MS,
            service_state: Some(valid_service_state(now)),
            ..Default::default()
        }
    }

    #[test]
    fn repair_is_unavailable_during_transitions_or_while_ready() {
        use ScmServiceStatus::*;
        let mut ev = base_companion_evidence(12_000);
        for (status, allowed) in [
            (Running, false),
            (StartPending, false),
            (StopPending, false),
            (Stopped, true),
            (Paused, true),
            (AccessDenied, true),
            (NotInstalled, false),
        ] {
            ev.scm_status = status;
            assert_eq!(
                evaluate_service_health(&ev).can_repair(),
                allowed,
                "{status:?}"
            );
        }
        ev.scm_status = Running;
        ev.desktop_build = "1".into();
        assert!(evaluate_service_health(&ev).can_repair());
    }

    #[test]
    fn legacy_marker_still_binds_the_current_agent_without_an_edition() {
        let marker: crate::config::ServiceInstanceMarker =
            serde_json::from_value(serde_json::json!({
                "service_instance_id": "svc-100-1000",
                "service_version": "0.8.0",
                "service_build": "38",
                "service_pid": 100,
                "active_session_id": 1,
                "agent_pid": 200,
                "updated_unix_ms": 12000
            }))
            .unwrap();
        let mut ev = base_companion_evidence(12_000);
        ev.expected_service_instance_id = Some(marker.service_instance_id);
        ev.expected_agent_pid = marker.agent_pid;
        assert!(evaluate_service_health(&ev).identity_trusted);
    }

    #[test]
    fn service_ready_requires_every_invariant() {
        let now = 100_000;
        let ready = evaluate_service_health(&base_companion_evidence(now));
        assert_eq!(ready.state, ServiceHealthState::ServiceReady);
        assert!(ready.service_mode_active);
        assert!(ready.identity_trusted);
        assert!(!ready.evidence.iter().any(|e| e.contains("secret-token")));
        assert!(!ready.evidence.iter().any(|e| e.contains("192.168.1.2")));

        // SCM stopped immediately downgrades even with a brand-new heartbeat!
        let mut stopped = base_companion_evidence(now);
        stopped.scm_status = ScmServiceStatus::Stopped;
        let snap = evaluate_service_health(&stopped);
        assert_eq!(snap.state, ServiceHealthState::Stopped);
        assert_eq!(snap.reason, ServiceHealthReason::ServiceStopped);
        assert!(!snap.service_mode_active);
        assert!(!snap.identity_trusted);

        // Missing & access denied SCM states.
        let mut missing = base_companion_evidence(now);
        missing.scm_status = ScmServiceStatus::NotInstalled;
        assert_eq!(
            evaluate_service_health(&missing).state,
            ServiceHealthState::NotInstalled
        );
        let mut denied = base_companion_evidence(now);
        denied.scm_status = ScmServiceStatus::AccessDenied;
        assert_eq!(
            evaluate_service_health(&denied).state,
            ServiceHealthState::AccessDenied
        );

        // Expired heartbeat (TTL 15s) and sleep/wake jump.
        let mut expired = base_companion_evidence(now);
        expired.service_state.as_mut().unwrap().updated_unix_ms = now - 15_001;
        let snap = evaluate_service_health(&expired);
        assert_eq!(snap.state, ServiceHealthState::Stale);
        assert_eq!(snap.reason, ServiceHealthReason::HeartbeatExpired);
        assert!(!snap.service_mode_active);

        // Future timestamp rejected immediately.
        let mut future = base_companion_evidence(now);
        future.service_state.as_mut().unwrap().updated_unix_ms = now + 1;
        let snap = evaluate_service_health(&future);
        assert_eq!(snap.state, ServiceHealthState::Stale);
        assert_eq!(snap.reason, ServiceHealthReason::HeartbeatFutureTimestamp);
        assert!(!snap.identity_trusted);

        // Legacy JSON missing schema/version/listener fields -> UpgradeRequired (never forged).
        let mut legacy = base_companion_evidence(now);
        legacy.service_state.as_mut().unwrap().schema_version = 0;
        let snap = evaluate_service_health(&legacy);
        assert_eq!(snap.state, ServiceHealthState::UpgradeRequired);
        assert_eq!(snap.reason, ServiceHealthReason::HeartbeatLegacySchema);
        assert!(!snap.service_mode_active);

        // Version and build mismatch.
        let mut ver_mismatch = base_companion_evidence(now);
        ver_mismatch.service_state.as_mut().unwrap().service_version = "0.7.4".into();
        let snap = evaluate_service_health(&ver_mismatch);
        assert_eq!(snap.state, ServiceHealthState::UpgradeRequired);
        assert_eq!(snap.reason, ServiceHealthReason::VersionMismatch);

        let mut build_mismatch = base_companion_evidence(now);
        build_mismatch.service_state.as_mut().unwrap().app_build = "37".into();
        let snap = evaluate_service_health(&build_mismatch);
        assert_eq!(snap.state, ServiceHealthState::UpgradeRequired);
        assert_eq!(snap.reason, ServiceHealthReason::BuildMismatch);

        // Session mismatch and service/agent instance mismatch.
        let mut sess_mismatch = base_companion_evidence(now);
        sess_mismatch.current_session_id = Some(2);
        assert_eq!(
            evaluate_service_health(&sess_mismatch).reason,
            ServiceHealthReason::SessionMismatch
        );

        let mut svc_inst_mismatch = base_companion_evidence(now);
        svc_inst_mismatch.expected_service_instance_id = Some("svc-999-2000".into());
        assert_eq!(
            evaluate_service_health(&svc_inst_mismatch).reason,
            ServiceHealthReason::ServiceInstanceMismatch
        );

        let mut agent_pid_mismatch = base_companion_evidence(now);
        agent_pid_mismatch.expected_agent_pid = Some(999);
        assert_eq!(
            evaluate_service_health(&agent_pid_mismatch).reason,
            ServiceHealthReason::AgentInstanceMismatch
        );

        // A failed agent respawn clears the marker PID while the previous
        // agent's last heartbeat can still be fresh.
        let mut no_agent = base_companion_evidence(now);
        no_agent.expected_agent_pid = None;
        let snap = evaluate_service_health(&no_agent);
        assert!(!snap.identity_trusted);
        assert_eq!(snap.reason, ServiceHealthReason::AgentInstanceMismatch);

        // Dead listener or accept loop.
        let mut no_listener = base_companion_evidence(now);
        no_listener.service_state.as_mut().unwrap().listener_bound = Some(false);
        assert_eq!(
            evaluate_service_health(&no_listener).reason,
            ServiceHealthReason::ListenerNotBound
        );

        let mut dead_loop = base_companion_evidence(now);
        dead_loop.service_state.as_mut().unwrap().accept_loop_alive = Some(false);
        assert_eq!(
            evaluate_service_health(&dead_loop).reason,
            ServiceHealthReason::AcceptLoopStopped
        );
    }

    #[test]
    fn desktop_host_never_sets_service_mode_active() {
        let ev = ServiceRuntimeEvidence {
            is_desktop_host: true,
            local_listener_port: Some(47890),
            local_accept_loop_alive: Some(true),
            ..Default::default()
        };
        let snap = evaluate_service_health(&ev);
        assert_eq!(snap.state, ServiceHealthState::DesktopMode);
        assert!(!snap.service_mode_active);
        assert!(snap.identity_trusted);
    }

    #[test]
    fn usb_health_separates_mapping_loopback_and_verified_wired_streaming() {
        let base_usb = UsbWatcherEvidence {
            tool_available: true,
            ready_device_count: 1,
            mapping_verified: true,
            bridge_listener_ready: true,
            quic_udp_port: 47890,
            bridge_tcp_port: 47891,
            redacted_device_hint: Some("…1234".into()),
            ..Default::default()
        };

        // Mapping verified + bridge ready without active session is NOT WiredStreaming.
        let idle = evaluate_usb_health(&base_usb, &SessionPathEvidence::default());
        assert_eq!(idle.state, UsbHealthState::BridgeReady);

        // Connected without USB bridge provenance (even if someone assumed loopback) -> PathUnconfirmed.
        let unproven = evaluate_usb_health(
            &base_usb,
            &SessionPathEvidence {
                connected: true,
                transport_kind: SessionTransportKind::None,
                from_usb_bridge: false,
                hello_completed: true,
                protocol_data_seen: true,
            },
        );
        assert_eq!(unproven.state, UsbHealthState::PathUnconfirmed);

        // DirectUdp without Hello/data -> PathUnconfirmed.
        let udp_no_data = evaluate_usb_health(
            &base_usb,
            &SessionPathEvidence {
                connected: true,
                transport_kind: SessionTransportKind::DirectUdp,
                from_usb_bridge: false,
                hello_completed: true,
                protocol_data_seen: false,
            },
        );
        assert_eq!(udp_no_data.state, UsbHealthState::PathUnconfirmed);

        // USB bridge before Hello -> Handshake.
        let handshake = evaluate_usb_health(
            &base_usb,
            &SessionPathEvidence {
                connected: true,
                transport_kind: SessionTransportKind::UsbBridge,
                from_usb_bridge: true,
                hello_completed: false,
                protocol_data_seen: false,
            },
        );
        assert_eq!(handshake.state, UsbHealthState::Handshake);

        // USB bridge + Hello without valid protocol data -> PathUnconfirmed.
        let no_data = evaluate_usb_health(
            &base_usb,
            &SessionPathEvidence {
                connected: true,
                transport_kind: SessionTransportKind::UsbBridge,
                from_usb_bridge: true,
                hello_completed: true,
                protocol_data_seen: false,
            },
        );
        assert_eq!(no_data.state, UsbHealthState::PathUnconfirmed);

        // ONLY USB bridge + Hello + valid protocol data -> WiredStreaming.
        let wired = evaluate_usb_health(
            &base_usb,
            &SessionPathEvidence {
                connected: true,
                transport_kind: SessionTransportKind::UsbBridge,
                from_usb_bridge: true,
                hello_completed: true,
                protocol_data_seen: true,
            },
        );
        assert_eq!(wired.state, UsbHealthState::WiredStreaming);
        assert!(
            format_health_summary_line(
                &SystemHealthSnapshot {
                    service: ServiceHealthSnapshot::default(),
                    usb: wired,
                },
                true
            )
            .contains("USB-C 有线传输")
        );

        // Unplug immediately revokes WiredStreaming -> Disconnected.
        let unplugged = evaluate_usb_health(
            &UsbWatcherEvidence {
                tool_available: true,
                recently_disconnected: true,
                ..Default::default()
            },
            &SessionPathEvidence::default(),
        );
        assert_eq!(unplugged.state, UsbHealthState::Disconnected);
    }

    #[test]
    fn redacts_serials_and_truncates_utf16_without_splitting_surrogates() {
        assert_eq!(redact_device_serial("R5CT1234567890"), "…7890");
        assert_eq!(redact_device_serial("1234"), "***");
        assert_eq!(redact_device_serial(""), "***");

        // 126 ASCII chars + 1 emoji (2 UTF-16 units = 128) truncated to 127 MUST drop the emoji.
        let s = format!("{}😀", "a".repeat(126));
        let truncated = truncate_utf16_no_split_surrogate(&s, TRAY_TOOLTIP_MAX_UTF16_UNITS);
        assert_eq!(truncated.encode_utf16().count(), 126);
        assert!(!truncated.contains('😀'));

        // 125 ASCII chars + 1 emoji (127 UTF-16 units) keeps the full emoji cleanly.
        let s2 = format!("{}😀", "a".repeat(125));
        let truncated2 = truncate_utf16_no_split_surrogate(&s2, TRAY_TOOLTIP_MAX_UTF16_UNITS);
        assert_eq!(truncated2.encode_utf16().count(), 127);
        assert!(truncated2.ends_with('😀'));
    }
}
