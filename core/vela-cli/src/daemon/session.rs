//! Live QUIC+mTLS remote session controller managed by the local `vela` daemon.
//!
//! Responsibilities:
//! - Connects via `vela_transport::connect_race_with_options` using the CLI's independent Ed25519 identity.
//! - Pipelines `Hello` + `ClientCapabilities(form_factor: "agent")` + `VideoStreamControl(paused: true)`
//!   so remote hosts keep 0-footprint video encoding while serving on-demand snapshots & sparse AX trees.
//! - Multiplexes correlated `request_id` waiters (`SnapshotRequest` via `StillFrame(gop_id = SNAPSHOT_GOP_ID)`,
//!   `AxTreeRequest`, `AxActionRequest`, `AgentError`) plus `WindowList`, `AxInspect`, `FileOffer`, `Clipboard`.
//! - Enforces default `dry-run` + `SafetyGate` + 3-level Action Ladder (`L1 semantic -> L2 virtual -> L3 primary`)
//!   + Six Clocks JSONL telemetry.

use std::collections::HashMap;
use std::fs;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, oneshot};
use vela_protocol::{
    AxElementNode, ControlMessage, HostDisplayInfo, InputEvent, MouseButton, Orientation,
    PROTOCOL_VERSION, SNAPSHOT_GOP_ID, ScrollPhase, StillFormat, StillFrameHeader, VideoCodec,
    WindowInfo, WindowLocationEntry,
};
use vela_transport::{ReceivedMedia, UsbTransportPriority, VelaSession, connect_race_with_options};

use crate::core::ApiResponse;
use crate::core::coords::{CoordSpace, rect_norm_to_norm1000, to_wire_norm, wire_norm_to_norm1000};
use crate::core::grid::overlay_norm1000_grid_for_format;
use crate::core::instant::InstantCommand;
use crate::core::keymap::parse_key_combo;
use crate::core::safety::{ActionContext, ExecutionMode, GateDecision, SafetyGate};
use crate::core::telemetry::{
    SixClocks, TelemetryRecord, append_record, default_telemetry_path, now_unix_ms,
};
use crate::process_group::ManagedProcessSupervisor;
use crate::store::{SavedCliHost, cli_client_id, ensure_cli_identity, state_dir, upsert_host};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectParams {
    pub host: SavedCliHost,
    #[serde(default)]
    pub pairing_token: Option<String>,
    #[serde(default)]
    pub display: Option<String>,
    #[serde(default = "default_virtual_width")]
    pub width: u16,
    #[serde(default = "default_virtual_height")]
    pub height: u16,
    #[serde(default)]
    pub live: bool,
    #[serde(default = "default_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
}

fn default_virtual_width() -> u16 {
    1440
}
fn default_virtual_height() -> u16 {
    900
}
fn default_idle_timeout_secs() -> u64 {
    600
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepSpec {
    pub action: String,
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
    #[serde(default)]
    pub x2: Option<f64>,
    #[serde(default)]
    pub y2: Option<f64>,
    #[serde(default)]
    pub dx: Option<f32>,
    #[serde(default)]
    pub dy: Option<f32>,
    #[serde(default)]
    pub coord_space: Option<CoordSpace>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub ax_action: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub combo: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub button: Option<String>,
    #[serde(default)]
    pub double: Option<bool>,
    #[serde(default)]
    pub ladder: Option<String>,
    #[serde(default)]
    pub force_borrow: Option<bool>,
    #[serde(default)]
    pub wait_ms: Option<u64>,
    #[serde(default)]
    pub window_id: Option<u32>,
    #[serde(default)]
    pub display: Option<String>,
}

/// Maximum number of auto-saved `vela_shot_*` PNG/WebP/JPEG files retained in
/// `~/.local/state/vela-cli/shots/` before oldest files are pruned automatically.
pub const MAX_RETAINED_SHOT_FILES: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotMeta {
    pub path: String,
    pub width: u16,
    pub height: u16,
    pub format: String,
    pub bytes: usize,
    pub gridded: bool,
}

/// In-memory snapshot payload returned by [`RemoteAgentSession::fetch_snapshot_bytes`].
#[derive(Debug, Clone)]
pub struct SnapshotBytes {
    pub bytes: Vec<u8>,
    pub width: u16,
    pub height: u16,
    pub format: StillFormat,
    pub gridded: bool,
}

/// Prunes auto-generated `vela_shot_*` files inside `dir`, retaining at most `max_files` newest
/// entries so long-running agent sessions never leak disk unboundedly. Unrelated files in `dir`
/// are untouched. Returns the number of deleted files.
pub fn prune_shot_dir(dir: &Path, max_files: usize) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut shots: Vec<(std::time::SystemTime, String, PathBuf)> = entries
        .filter_map(|res| res.ok())
        .filter_map(|entry| {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("vela_shot_") || !path.is_file() {
                return None;
            }
            let modified = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(std::time::UNIX_EPOCH);
            Some((modified, name, path))
        })
        .collect();
    if shots.len() <= max_files {
        return 0;
    }
    shots.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let to_remove = shots.len().saturating_sub(max_files);
    let mut removed = 0usize;
    for (_, _, path) in shots.into_iter().take(to_remove) {
        if fs::remove_file(path).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AxTreePayload {
    pub generation: u32,
    pub window_id: Option<u32>,
    pub truncated: bool,
    pub elapsed_ms: u16,
    pub elements: Vec<AxElementNode>,
}

enum SnapshotReply {
    Frame(StillFrameHeader, Bytes),
    Error {
        code: String,
        message: String,
        retryable: bool,
    },
}

enum AxTreeReply {
    Tree(Arc<AxTreePayload>),
    Error {
        code: String,
        message: String,
        retryable: bool,
    },
}

enum AxActionReply {
    Result {
        ok: bool,
        error_code: Option<String>,
        message: String,
        retryable: bool,
    },
    Error {
        code: String,
        message: String,
        retryable: bool,
    },
}

#[derive(Debug, Clone)]
struct ActiveAppState {
    bundle_id: String,
    app_name: String,
    is_terminal: bool,
}

#[derive(Debug, Clone)]
struct FocusNoticeState {
    reason: String,
    x_norm: f32,
    y_norm: f32,
    at: Instant,
}

#[derive(Debug, Clone)]
struct AgentErrorState {
    code: String,
    message: String,
    retryable: bool,
    at: Instant,
}

type AxInspectPayload = (String, String, String, Vec<String>);
type WindowLocationsReply = Result<Vec<WindowLocationEntry>, Box<ApiResponse>>;

struct SharedState {
    host_name: String,
    host_os: String,
    remote_label: String,
    observed_fingerprint: String,
    display_width: u16,
    display_height: u16,
    scale: u8,
    active_display_id: String,
    virtual_supported: bool,
    displays: Vec<HostDisplayInfo>,
    active_app: Option<ActiveAppState>,
    last_focus_notice: Option<FocusNoticeState>,
    last_unsolicited_error: Option<AgentErrorState>,
    last_clipboard: String,
    last_ax_tree: Option<Arc<AxTreePayload>>,
    last_idle_still: Option<(StillFrameHeader, Bytes)>,
    recent_typed_text: String,
    disconnected_reason: Option<String>,

    hello_ack_waiter: Option<oneshot::Sender<Result<(), String>>>,
    window_list_waiters: Vec<oneshot::Sender<Vec<WindowInfo>>>,
    ax_inspect_waiters: Vec<oneshot::Sender<AxInspectPayload>>,
    snapshot_waiters: HashMap<u32, oneshot::Sender<SnapshotReply>>,
    ax_tree_waiters: HashMap<u32, oneshot::Sender<AxTreeReply>>,
    ax_action_waiters: HashMap<u32, oneshot::Sender<AxActionReply>>,
    window_locations_waiters: HashMap<u32, oneshot::Sender<WindowLocationsReply>>,
    file_response_waiters: HashMap<u64, oneshot::Sender<(bool, String)>>,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            host_name: String::new(),
            host_os: "unknown".into(),
            remote_label: String::new(),
            observed_fingerprint: String::new(),
            display_width: 1440,
            display_height: 900,
            scale: 2,
            active_display_id: "virtual".into(),
            virtual_supported: true,
            displays: Vec::new(),
            active_app: None,
            last_focus_notice: None,
            last_unsolicited_error: None,
            last_clipboard: String::new(),
            last_ax_tree: None,
            last_idle_still: None,
            recent_typed_text: String::new(),
            disconnected_reason: None,
            hello_ack_waiter: None,
            window_list_waiters: Vec::new(),
            ax_inspect_waiters: Vec::new(),
            snapshot_waiters: HashMap::new(),
            ax_tree_waiters: HashMap::new(),
            ax_action_waiters: HashMap::new(),
            window_locations_waiters: HashMap::new(),
            file_response_waiters: HashMap::new(),
        }
    }
}

pub struct RemoteAgentSession {
    session: Arc<VelaSession>,
    state: Arc<Mutex<SharedState>>,
    safety: Mutex<SafetyGate>,
    mode: ExecutionMode,
    host_alias: String,
    telemetry_path: PathBuf,
    next_req_id: AtomicU32,
    next_transfer_id: AtomicU64,
    last_activity: Mutex<Instant>,
    idle_timeout: Duration,
    closed_notify: Arc<Notify>,
    emergency_stopped: Arc<AtomicBool>,
    emergency_stop_notify: Arc<Notify>,
    process_supervisor: Arc<ManagedProcessSupervisor>,
    ctrl_task: tokio::task::AbortHandle,
    media_task: tokio::task::AbortHandle,
}

impl Drop for RemoteAgentSession {
    fn drop(&mut self) {
        let _ = self.process_supervisor.kill_all_immediate();
        self.ctrl_task.abort();
        self.media_task.abort();
        self.session.close();
    }
}

fn connection_failure(reason: String, fallback: &str) -> Box<ApiResponse> {
    if vela_transport::is_auth_rejection(&reason) {
        Box::new(ApiResponse::err("PAIRING_REJECTED", reason, false))
    } else {
        Box::new(ApiResponse::err(fallback, reason, true))
    }
}

impl RemoteAgentSession {
    pub async fn connect(params: ConnectParams) -> Result<Self, Box<ApiResponse>> {
        let t_start = Instant::now();
        let identity = ensure_cli_identity()
            .map_err(|e| Box::new(ApiResponse::err("IDENTITY_ERROR", e, false)))?;

        let addrs = resolve_socket_addrs(&params.host);
        let p2p_id = (!params.host.p2p_endpoint_id.trim().is_empty())
            .then_some(params.host.p2p_endpoint_id.as_str());
        let pinned_fp = (!params.host.fingerprint.trim().is_empty())
            .then_some(params.host.fingerprint.as_str());

        if addrs.is_empty() && p2p_id.is_none() {
            return Err(Box::new(ApiResponse::err(
                "NO_ENDPOINT",
                format!(
                    "Host '{}' has no resolvable IP or P2P endpoint ID",
                    params.host.name
                ),
                false,
            )));
        }

        let (raw_session, remote_label, observed_fp) = connect_race_with_options(
            &addrs,
            pinned_fp,
            p2p_id,
            p2p_id.is_some(),
            None,
            None,
            UsbTransportPriority::PreferLan,
            Duration::from_secs(10),
        )
        .await
        .map_err(|e| connection_failure(e.to_string(), "CONNECT_FAILED"))?;

        let session = Arc::new(raw_session);
        let state = Arc::new(Mutex::new(SharedState {
            remote_label: remote_label.clone(),
            observed_fingerprint: observed_fp.clone(),
            host_os: params.host.host_os.clone(),
            ..SharedState::default()
        }));

        let (ack_tx, ack_rx) = oneshot::channel();
        state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .hello_ack_waiter = Some(ack_tx);

        let closed_notify = Arc::new(Notify::new());
        let emergency_stopped = Arc::new(AtomicBool::new(false));
        let emergency_stop_notify = Arc::new(Notify::new());
        let process_supervisor = Arc::new(ManagedProcessSupervisor::new());

        let ctrl_sess = Arc::clone(&session);
        let ctrl_state = Arc::clone(&state);
        let ctrl_closed = Arc::clone(&closed_notify);
        let ctrl_emergency_stopped = Arc::clone(&emergency_stopped);
        let ctrl_emergency_notify = Arc::clone(&emergency_stop_notify);
        let ctrl_supervisor = Arc::clone(&process_supervisor);
        let ctrl_task = tokio::spawn(async move {
            loop {
                match ctrl_sess.recv_control().await {
                    Ok(msg) => {
                        let is_emergency_stop = matches!(
                            &msg,
                            ControlMessage::AgentError { code, .. }
                                if code.eq_ignore_ascii_case("EMERGENCY_STOP")
                        );
                        let is_disconnect = matches!(msg, ControlMessage::Disconnect);
                        if is_emergency_stop {
                            let _ = ctrl_supervisor.kill_all_immediate();
                            ctrl_emergency_stopped.store(true, Ordering::SeqCst);
                        } else if is_disconnect {
                            let _ = ctrl_supervisor.kill_all_immediate();
                        }
                        handle_host_control(&ctrl_state, msg);
                        if is_emergency_stop {
                            ctrl_emergency_notify.notify_waiters();
                            ctrl_closed.notify_waiters();
                            ctrl_sess.close();
                            break;
                        }
                        if is_disconnect {
                            ctrl_closed.notify_waiters();
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = ctrl_supervisor.kill_all_immediate();
                        let mut st = ctrl_state.lock().unwrap_or_else(|e| e.into_inner());
                        let reason = e.to_string();
                        if st.disconnected_reason.is_none() {
                            st.disconnected_reason = Some(reason.clone());
                        }
                        if let Some(tx) = st.hello_ack_waiter.take() {
                            let _ = tx.send(Err(reason.clone()));
                        }
                        for (_, tx) in st.snapshot_waiters.drain() {
                            let _ = tx.send(SnapshotReply::Error {
                                code: "DISCONNECTED".into(),
                                message: reason.clone(),
                                retryable: true,
                            });
                        }
                        for (_, tx) in st.ax_tree_waiters.drain() {
                            let _ = tx.send(AxTreeReply::Error {
                                code: "DISCONNECTED".into(),
                                message: reason.clone(),
                                retryable: true,
                            });
                        }
                        for (_, tx) in st.ax_action_waiters.drain() {
                            let _ = tx.send(AxActionReply::Error {
                                code: "DISCONNECTED".into(),
                                message: reason.clone(),
                                retryable: true,
                            });
                        }
                        for (_, tx) in st.window_locations_waiters.drain() {
                            let _ = tx.send(Err(Box::new(ApiResponse::err(
                                "DISCONNECTED",
                                reason.clone(),
                                true,
                            ))));
                        }
                        ctrl_closed.notify_waiters();
                        break;
                    }
                }
            }
        })
        .abort_handle();

        let media_sess = Arc::clone(&session);
        let media_state = Arc::clone(&state);
        let media_task = tokio::spawn(async move {
            loop {
                match media_sess.recv_media().await {
                    Ok(ReceivedMedia::Still { header, payload }) => {
                        let mut st = media_state.lock().unwrap_or_else(|e| e.into_inner());
                        if header.gop_id == SNAPSHOT_GOP_ID {
                            if let Some(tx) = st.snapshot_waiters.remove(&header.frame_id) {
                                let _ = tx.send(SnapshotReply::Frame(header, payload));
                            }
                        } else {
                            st.last_idle_still = Some((header, payload));
                        }
                    }
                    Ok(ReceivedMedia::Video { .. }) | Ok(ReceivedMedia::Audio { .. }) => {}
                    Err(_) => break,
                }
            }
        })
        .abort_handle();

        let orientation = if params.height > params.width {
            Orientation::Portrait
        } else {
            Orientation::Landscape
        };
        let hello = ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: format!("Vela Agent CLI ({})", cli_client_id()),
            width: params.width.max(640),
            height: params.height.max(480),
            scale: 2,
            orientation,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: params.pairing_token.clone(),
            client_id: Some(cli_client_id()),
        };
        if let Err(e) = session.send_control(&hello).await {
            ctrl_task.abort();
            media_task.abort();
            return Err(Box::new(ApiResponse::err(
                "HANDSHAKE_FAILED",
                e.to_string(),
                true,
            )));
        }

        let caps = ControlMessage::ClientCapabilities {
            max_refresh_hz: 60,
            form_factor: "agent".into(),
            display_placement: "right".into(),
            supports_hevc_10bit: false,
            supports_hevc_444: false,
            supports_client_cursor: false,
            supports_stylus: false,
            supports_client_mic: false,
            color_primaries: None,
            color_transfer: None,
        };
        let _ = session.send_control(&caps).await;
        let _ = session
            .send_control(&ControlMessage::VideoStreamControl { paused: true })
            .await;

        match tokio::time::timeout(Duration::from_secs(8), ack_rx).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(reason))) => {
                ctrl_task.abort();
                media_task.abort();
                return Err(connection_failure(reason, "HANDSHAKE_FAILED"));
            }
            _ => {
                ctrl_task.abort();
                media_task.abort();
                return Err(Box::new(ApiResponse::err(
                    "HANDSHAKE_TIMEOUT",
                    "timed out waiting for HelloAck from remote host",
                    true,
                )));
            }
        }

        tokio::time::sleep(Duration::from_millis(60)).await;

        if let Some(ref target) = params.display {
            let trimmed = target.trim();
            if !trimmed.is_empty() {
                let _ = session
                    .send_control(&ControlMessage::DisplayTargetControl {
                        target: trimmed.to_string(),
                    })
                    .await;
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        }

        let (host_name, host_os) = {
            let st = state.lock().unwrap_or_else(|e| e.into_inner());
            (st.host_name.clone(), st.host_os.clone())
        };
        let mut updated_host = params.host.clone();
        if !observed_fp.is_empty() && updated_host.fingerprint.is_empty() {
            updated_host.fingerprint = observed_fp.clone();
        }
        if !host_os.is_empty() && host_os != "unknown" {
            updated_host.host_os = host_os;
        }
        if updated_host.name.is_empty() && !host_name.is_empty() {
            updated_host.name = host_name.clone();
        }
        let _ = upsert_host(updated_host);

        let salt = format!("{}:{}", identity.fingerprint_hex(), now_unix_ms());
        let mode = if params.live {
            ExecutionMode::Live
        } else {
            ExecutionMode::DryRun
        };
        let tel_path = default_telemetry_path(&state_dir());

        let me = Self {
            session,
            state,
            safety: Mutex::new(SafetyGate::new(salt)),
            mode,
            host_alias: if params.host.name.is_empty() {
                host_name
            } else {
                params.host.name
            },
            telemetry_path: tel_path,
            next_req_id: AtomicU32::new(1),
            next_transfer_id: AtomicU64::new(1),
            last_activity: Mutex::new(Instant::now()),
            idle_timeout: Duration::from_secs(params.idle_timeout_secs.max(30)),
            closed_notify,
            emergency_stopped,
            emergency_stop_notify,
            process_supervisor,
            ctrl_task,
            media_task,
        };

        me.record_telemetry(
            "connect",
            mode == ExecutionMode::DryRun,
            true,
            None,
            SixClocks {
                transport_ms: Some(ms_since(t_start)),
                total_ms: ms_since(t_start),
                ..SixClocks::default()
            },
        );
        Ok(me)
    }

    pub fn is_disconnected(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .disconnected_reason
            .is_some()
            || self.session.is_closed()
    }

    /// Returns the managed child-process group supervisor bound to this session.
    /// Any process spawned through it is killed immediately (`<15ms`, 0 orphans) upon
    /// `ControlMessage::AgentError(code = "EMERGENCY_STOP")`, unexpected disconnect, or teardown.
    pub fn process_supervisor(&self) -> Arc<ManagedProcessSupervisor> {
        Arc::clone(&self.process_supervisor)
    }

    pub fn is_emergency_stopped(&self) -> bool {
        self.emergency_stopped.load(Ordering::Acquire)
    }

    pub fn emergency_stop_notify(&self) -> Arc<Notify> {
        Arc::clone(&self.emergency_stop_notify)
    }

    pub fn closed_notify(&self) -> Arc<Notify> {
        Arc::clone(&self.closed_notify)
    }

    pub fn is_idle_expired(&self) -> bool {
        self.last_activity
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed()
            >= self.idle_timeout
    }

    pub fn active_display_id(&self) -> String {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_display_id
            .clone()
    }

    pub fn touch_activity(&self) {
        *self.last_activity.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    fn alloc_req_id(&self) -> u32 {
        loop {
            let id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
            if id != 0 {
                return id;
            }
        }
    }

    fn record_telemetry(
        &self,
        cmd: &str,
        dry_run: bool,
        ok: bool,
        error_code: Option<&str>,
        clocks: SixClocks,
    ) {
        let rec = TelemetryRecord {
            ts_unix_ms: now_unix_ms(),
            cmd: cmd.to_string(),
            host: Some(self.host_alias.clone()),
            dry_run,
            ok,
            error_code: error_code.map(str::to_string),
            clocks,
        };
        let _ = append_record(&self.telemetry_path, &rec);
    }

    pub fn status_json(&self) -> ApiResponse {
        self.touch_activity();
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let idle_secs = self
            .last_activity
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed()
            .as_secs();
        ApiResponse::ok(json!({
            "connected": st.disconnected_reason.is_none() && !self.session.is_closed(),
            "disconnected_reason": st.disconnected_reason,
            "host_name": st.host_name,
            "host_os": st.host_os,
            "remote": st.remote_label,
            "fingerprint": st.observed_fingerprint,
            "mode": self.mode.as_str(),
            "video_paused": true,
            "single_active_session_notice": "Vela host enforces one active remote session at a time; disconnecting releases the host for mobile/desktop viewers.",
            "active_display_id": st.active_display_id,
            "display_width": st.display_width,
            "display_height": st.display_height,
            "scale": st.scale,
            "virtual_supported": st.virtual_supported,
            "displays_count": st.displays.len(),
            "active_app": st.active_app.as_ref().map(|a| json!({
                "bundle_id": a.bundle_id,
                "app_name": a.app_name,
                "is_terminal": a.is_terminal,
            })),
            "idle_secs": idle_secs,
            "idle_timeout_secs": self.idle_timeout.as_secs(),
        }))
    }

    pub async fn disconnect(&self) -> ApiResponse {
        let _ = self.process_supervisor.kill_all_immediate();
        let _ = self.session.send_control(&ControlMessage::Disconnect).await;
        tokio::time::sleep(Duration::from_millis(25)).await;
        self.session.close();
        self.ctrl_task.abort();
        self.media_task.abort();
        self.closed_notify.notify_waiters();
        ApiResponse::ok(json!({ "disconnected": true }))
    }

    pub fn displays_json(&self) -> ApiResponse {
        self.touch_activity();
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        ApiResponse::ok(json!({
            "active_display_id": st.active_display_id,
            "virtual_supported": st.virtual_supported,
            "displays": st.displays,
        }))
    }

    pub async fn list_windows(&self) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        let (tx, rx) = oneshot::channel();
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .window_list_waiters
            .push(tx);
        if let Err(e) = self
            .session
            .send_control(&ControlMessage::WindowListRequest)
            .await
        {
            return ApiResponse::err("SEND_FAILED", e.to_string(), true);
        }
        match tokio::time::timeout(Duration::from_secs(5), rx).await {
            Ok(Ok(windows)) => {
                let clocks = SixClocks {
                    transport_ms: Some(ms_since(t0)),
                    total_ms: ms_since(t0),
                    ..SixClocks::default()
                };
                self.record_telemetry("windows", false, true, None, clocks.clone());
                ApiResponse::ok_with_clocks(json!({ "windows": windows }), clocks)
            }
            _ => {
                let err =
                    ApiResponse::err("TIMEOUT", "timed out waiting for WindowListResponse", true);
                self.record_telemetry(
                    "windows",
                    false,
                    false,
                    Some("TIMEOUT"),
                    SixClocks {
                        total_ms: ms_since(t0),
                        ..SixClocks::default()
                    },
                );
                err
            }
        }
    }

    async fn query_window_locations_raw(
        &self,
        app_filter: Option<String>,
    ) -> Result<(Vec<WindowLocationEntry>, SixClocks), Box<ApiResponse>> {
        self.touch_activity();
        let t0 = Instant::now();
        let req_id = self.alloc_req_id();
        let (tx, rx) = oneshot::channel();
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .window_locations_waiters
            .insert(req_id, tx);
        if let Err(e) = self
            .session
            .send_control(&ControlMessage::WindowLocationsRequest {
                request_id: req_id,
                app_filter,
            })
            .await
        {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .window_locations_waiters
                .remove(&req_id);
            return Err(Box::new(ApiResponse::err(
                "SEND_FAILED",
                e.to_string(),
                true,
            )));
        }
        match tokio::time::timeout(Duration::from_secs(5), rx).await {
            Ok(Ok(Ok(windows))) => {
                let clocks = SixClocks {
                    transport_ms: Some(ms_since(t0)),
                    total_ms: ms_since(t0),
                    ..SixClocks::default()
                };
                Ok((windows, clocks))
            }
            Ok(Ok(Err(err))) => Err(err),
            _ => {
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .window_locations_waiters
                    .remove(&req_id);
                let err = ApiResponse::err(
                    "TIMEOUT",
                    "timed out waiting for WindowLocationsResponse",
                    true,
                );
                self.record_telemetry(
                    "windows",
                    false,
                    false,
                    Some("TIMEOUT"),
                    SixClocks {
                        total_ms: ms_since(t0),
                        ..SixClocks::default()
                    },
                );
                Err(Box::new(err))
            }
        }
    }

    pub async fn list_window_locations(&self, app_filter: Option<String>) -> ApiResponse {
        match self.query_window_locations_raw(app_filter).await {
            Ok((windows, clocks)) => {
                self.record_telemetry("windows", false, true, None, clocks.clone());
                ApiResponse::ok_with_clocks(json!({ "windows": windows }), clocks)
            }
            Err(err) => *err,
        }
    }

    async fn resolve_window_id_from_app(
        &self,
        app: &str,
        prefer_moved: bool,
    ) -> Result<u32, Box<ApiResponse>> {
        let query = app.trim();
        if query.is_empty() {
            return Err(Box::new(ApiResponse::err(
                "INVALID_ARG",
                "app name must not be empty",
                false,
            )));
        }
        let (windows, _) = self
            .query_window_locations_raw(Some(query.to_string()))
            .await?;
        let needle = query.to_ascii_lowercase();
        let rank = |w: &&WindowLocationEntry| -> (u8, bool, bool) {
            let app_l = w.app_name.to_ascii_lowercase();
            let bundle_l = w.bundle_id.to_ascii_lowercase();
            let title_l = w.title.to_ascii_lowercase();
            let tier = if app_l == needle || bundle_l == needle {
                2
            } else if app_l.contains(&needle)
                || bundle_l.contains(&needle)
                || title_l.contains(&needle)
            {
                1
            } else {
                0
            };
            (tier, prefer_moved && w.moved_by_vela, w.is_frontmost)
        };
        windows
            .iter()
            .filter(|w| rank(w).0 > 0)
            .max_by_key(|w| rank(w))
            .or_else(|| {
                windows
                    .iter()
                    .max_by_key(|w| (prefer_moved && w.moved_by_vela, w.is_frontmost))
            })
            .map(|w| w.window_id)
            .ok_or_else(|| {
                Box::new(ApiResponse::err(
                    "WINDOW_NOT_FOUND",
                    format!("no remote window matching app '{query}'"),
                    false,
                ))
            })
    }

    pub async fn ax_inspect(&self, x: f64, y: f64, coord_space: CoordSpace) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        let (dw, dh) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (st.display_width, st.display_height)
        };
        let (x_norm, y_norm) = match to_wire_norm(x, y, coord_space, dw, dh) {
            Ok(v) => v,
            Err(e) => return ApiResponse::err("INVALID_COORDS", e, false),
        };
        let (tx, rx) = oneshot::channel();
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ax_inspect_waiters
            .push(tx);
        if let Err(e) = self
            .session
            .send_control(&ControlMessage::AxInspectRequest { x_norm, y_norm })
            .await
        {
            return ApiResponse::err("SEND_FAILED", e.to_string(), true);
        }
        match tokio::time::timeout(Duration::from_secs(4), rx).await {
            Ok(Ok((role, title, text, actions))) => {
                let clocks = SixClocks {
                    transport_ms: Some(ms_since(t0)),
                    total_ms: ms_since(t0),
                    ..SixClocks::default()
                };
                ApiResponse::ok_with_clocks(
                    json!({
                        "x_norm": x_norm,
                        "y_norm": y_norm,
                        "role": role,
                        "title": title,
                        "text": text,
                        "actions": actions,
                    }),
                    clocks,
                )
            }
            _ => ApiResponse::err("TIMEOUT", "timed out waiting for AxInspectResponse", true),
        }
    }

    /// Fetches a snapshot frame purely in memory (optionally overlaying the `norm1000` grid)
    /// without forcing temporary disk writes.
    pub async fn fetch_snapshot_bytes(
        &self,
        display_id: Option<String>,
        window_id: Option<u32>,
        max_width: u16,
        format: StillFormat,
        grid: bool,
    ) -> Result<(SnapshotBytes, f64), Box<ApiResponse>> {
        let t0 = Instant::now();
        let req_id = self.alloc_req_id();
        let (tx, rx) = oneshot::channel();
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot_waiters
            .insert(req_id, tx);

        let req = ControlMessage::SnapshotRequest {
            request_id: req_id,
            display_id,
            window_id,
            max_width: if max_width == 0 { 1280 } else { max_width },
            format,
        };
        if let Err(e) = self.session.send_control(&req).await {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .snapshot_waiters
                .remove(&req_id);
            return Err(Box::new(ApiResponse::err(
                "SEND_FAILED",
                e.to_string(),
                true,
            )));
        }

        let (hdr, raw_bytes) = match tokio::time::timeout(Duration::from_secs(8), rx).await {
            Ok(Ok(SnapshotReply::Frame(hdr, bytes))) => (hdr, bytes),
            Ok(Ok(SnapshotReply::Error {
                code,
                message,
                retryable,
            })) => {
                return Err(Box::new(ApiResponse::err(code, message, retryable)));
            }
            _ => {
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .snapshot_waiters
                    .remove(&req_id);
                let fallback = self
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .last_idle_still
                    .clone();
                if let Some((hdr, bytes)) = fallback {
                    (hdr, bytes)
                } else {
                    return Err(Box::new(ApiResponse::err(
                        "TIMEOUT",
                        "timed out waiting for SnapshotRequest StillFrame (ensure host is Vela v0.8+)",
                        true,
                    )));
                }
            }
        };
        let capture_and_transport_ms = ms_since(t0);

        let (final_bytes, gridded, saved_format) =
            if grid && matches!(hdr.format, StillFormat::Png | StillFormat::Jpeg) {
                match overlay_norm1000_grid_for_format(&raw_bytes, hdr.format) {
                    Ok(overlaid) => (overlaid, true, StillFormat::Png),
                    Err(_) => (raw_bytes.to_vec(), false, hdr.format),
                }
            } else {
                (raw_bytes.to_vec(), false, hdr.format)
            };

        Ok((
            SnapshotBytes {
                bytes: final_bytes,
                width: hdr.width,
                height: hdr.height,
                format: saved_format,
                gridded,
            },
            capture_and_transport_ms,
        ))
    }

    async fn fetch_snapshot_raw(
        &self,
        display_id: Option<String>,
        window_id: Option<u32>,
        max_width: u16,
        format: StillFormat,
        out_path: Option<PathBuf>,
        grid: bool,
    ) -> Result<(SnapshotMeta, f64), Box<ApiResponse>> {
        let (snap, capture_and_transport_ms) = self
            .fetch_snapshot_bytes(display_id, window_id, max_width, format, grid)
            .await?;

        let ext = match snap.format {
            StillFormat::Png => "png",
            StillFormat::WebP => "webp",
            StillFormat::Jpeg => "jpg",
        };
        let managed_shots_dir = out_path.is_none().then(|| state_dir().join("shots"));
        let dest = out_path.unwrap_or_else(|| {
            let req_id = self.alloc_req_id();
            managed_shots_dir
                .as_ref()
                .expect("managed_shots_dir present when out_path is None")
                .join(format!("vela_shot_{}_{}.{ext}", now_unix_ms(), req_id))
        });
        if let Some(parent) = dest.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(&dest, &snap.bytes).map_err(|e| {
            Box::new(ApiResponse::err(
                "IO_ERROR",
                format!("failed writing snapshot: {e}"),
                false,
            ))
        })?;
        if let Some(ref shots_dir) = managed_shots_dir {
            let _ = prune_shot_dir(shots_dir, MAX_RETAINED_SHOT_FILES);
        }

        let meta = SnapshotMeta {
            path: dest.display().to_string(),
            width: snap.width,
            height: snap.height,
            format: format!("{:?}", snap.format).to_ascii_lowercase(),
            bytes: snap.bytes.len(),
            gridded: snap.gridded,
        };
        Ok((meta, capture_and_transport_ms))
    }

    async fn fetch_ax_tree_raw(
        &self,
        display_id: Option<String>,
        window_id: Option<u32>,
        max_depth: u8,
        max_nodes: u16,
    ) -> Result<(Arc<AxTreePayload>, f64), Box<ApiResponse>> {
        let t0 = Instant::now();
        let req_id = self.alloc_req_id();
        let (tx, rx) = oneshot::channel();
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ax_tree_waiters
            .insert(req_id, tx);

        let req = ControlMessage::AxTreeRequest {
            request_id: req_id,
            display_id,
            window_id,
            max_depth,
            max_nodes,
        };
        if let Err(e) = self.session.send_control(&req).await {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ax_tree_waiters
                .remove(&req_id);
            return Err(Box::new(ApiResponse::err(
                "SEND_FAILED",
                e.to_string(),
                true,
            )));
        }

        match tokio::time::timeout(Duration::from_secs(5), rx).await {
            Ok(Ok(AxTreeReply::Tree(tree))) => Ok((tree, ms_since(t0))),
            Ok(Ok(AxTreeReply::Error {
                code,
                message,
                retryable,
            })) => Err(Box::new(ApiResponse::err(code, message, retryable))),
            _ => {
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .ax_tree_waiters
                    .remove(&req_id);
                Err(Box::new(ApiResponse::err(
                    "TIMEOUT",
                    "timed out waiting for AxTreeResponse",
                    true,
                )))
            }
        }
    }

    pub async fn shot(
        &self,
        out_path: Option<PathBuf>,
        display_id: Option<String>,
        window_id: Option<u32>,
        max_width: u16,
        format: StillFormat,
        grid: bool,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        match self
            .fetch_snapshot_raw(display_id, window_id, max_width, format, out_path, grid)
            .await
        {
            Ok((meta, cap_ms)) => {
                let clocks = SixClocks {
                    capture_ms: Some(cap_ms),
                    total_ms: ms_since(t0),
                    ..SixClocks::default()
                };
                self.record_telemetry("shot", false, true, None, clocks.clone());
                ApiResponse::ok_with_clocks(
                    json!({
                        "snapshot": meta,
                        "coord_space": CoordSpace::Norm1000.as_str(),
                    }),
                    clocks,
                )
            }
            Err(err) => {
                self.record_telemetry(
                    "shot",
                    false,
                    false,
                    err.error.as_ref().map(|e| e.code.as_str()),
                    SixClocks {
                        total_ms: ms_since(t0),
                        ..SixClocks::default()
                    },
                );
                *err
            }
        }
    }

    pub async fn tree(
        &self,
        display_id: Option<String>,
        window_id: Option<u32>,
        max_depth: u8,
        max_nodes: u16,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        match self
            .fetch_ax_tree_raw(display_id, window_id, max_depth, max_nodes)
            .await
        {
            Ok((tree, cap_ms)) => {
                let clocks = SixClocks {
                    capture_ms: Some(f64::from(tree.elapsed_ms)),
                    transport_ms: Some((cap_ms - f64::from(tree.elapsed_ms)).max(0.0)),
                    total_ms: ms_since(t0),
                    ..SixClocks::default()
                };
                self.record_telemetry("tree", false, true, None, clocks.clone());
                ApiResponse::ok_with_clocks(
                    json!({
                        "tree": format_tree_with_norm1000(&tree),
                    }),
                    clocks,
                )
            }
            Err(err) => {
                self.record_telemetry(
                    "tree",
                    false,
                    false,
                    err.error.as_ref().map(|e| e.code.as_str()),
                    SixClocks {
                        total_ms: ms_since(t0),
                        ..SixClocks::default()
                    },
                );
                *err
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn state_observe(
        &self,
        out_path: Option<PathBuf>,
        display_id: Option<String>,
        window_id: Option<u32>,
        max_width: u16,
        max_depth: u8,
        max_nodes: u16,
        format: StillFormat,
        grid: bool,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        let (snap_res, tree_res) = tokio::join!(
            self.fetch_snapshot_raw(
                display_id.clone(),
                window_id,
                max_width,
                format,
                out_path,
                grid,
            ),
            self.fetch_ax_tree_raw(display_id, window_id, max_depth, max_nodes),
        );

        let (snapshot, snap_ms) = match snap_res {
            Ok(v) => v,
            Err(err) => {
                self.record_telemetry(
                    "state",
                    false,
                    false,
                    err.error.as_ref().map(|e| e.code.as_str()),
                    SixClocks {
                        total_ms: ms_since(t0),
                        ..SixClocks::default()
                    },
                );
                return *err;
            }
        };

        let (tree_val, tree_warning) = match tree_res {
            Ok((tree, _)) => (Some(format_tree_with_norm1000(&tree)), None),
            Err(err) => (
                None,
                err.error
                    .map(|e| json!({ "code": e.code, "message": e.message })),
            ),
        };

        let active_display_id = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_display_id
            .clone();

        let clocks = SixClocks {
            capture_ms: Some(snap_ms),
            total_ms: ms_since(t0),
            ..SixClocks::default()
        };
        self.record_telemetry("state", false, true, None, clocks.clone());
        ApiResponse::ok_with_clocks(
            json!({
                "active_display_id": active_display_id,
                "coord_space": CoordSpace::Norm1000.as_str(),
                "snapshot": snapshot,
                "tree": tree_val,
                "tree_warning": tree_warning,
            }),
            clocks,
        )
    }

    fn lookup_cached_node_by_token(&self, token: &str) -> Option<AxElementNode> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.last_ax_tree
            .as_ref()?
            .elements
            .iter()
            .find(|e| e.token == token)
            .cloned()
    }

    fn lookup_cached_node_at_point(&self, x_norm: f32, y_norm: f32) -> Option<AxElementNode> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let tree = st.last_ax_tree.as_ref()?;
        tree.elements
            .iter()
            .filter(|e| {
                let [x, y, w, h] = e.rect_norm;
                w > 0.0
                    && h > 0.0
                    && x_norm >= x
                    && x_norm <= x + w
                    && y_norm >= y
                    && y_norm <= y + h
            })
            .min_by(|a, b| {
                let area_a = a.rect_norm[2] * a.rect_norm[3];
                let area_b = b.rect_norm[2] * b.rect_norm[3];
                area_a
                    .partial_cmp(&area_b)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .cloned()
    }

    fn evaluate_gate(
        &self,
        ctx: &ActionContext<'_>,
        execute: bool,
        dry_run: bool,
        confirm: Option<&str>,
    ) -> GateDecision {
        self.safety
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .evaluate(ctx, self.mode, execute, dry_run, confirm)
    }

    async fn check_recent_host_rejection(&self, since: Instant) -> Option<ApiResponse> {
        tokio::time::sleep(Duration::from_millis(35)).await;
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref err) = st.last_unsolicited_error
            && err.at >= since
        {
            return Some(ApiResponse::err(
                err.code.clone(),
                err.message.clone(),
                err.retryable,
            ));
        }
        if let Some(ref notice) = st.last_focus_notice
            && notice.at >= since
        {
            return Some(ApiResponse::err(
                "FOCUS_REQUIRED",
                format!(
                    "{} (at norm1000={:?}; re-issue with --force-borrow + --confirm only with user approval)",
                    notice.reason,
                    wire_norm_to_norm1000(notice.x_norm, notice.y_norm)
                ),
                true,
            ));
        }
        None
    }

    pub async fn act(
        &self,
        token: String,
        action: String,
        text: Option<String>,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        let cached = self.lookup_cached_node_by_token(&token);
        let label = cached.as_ref().map(|n| n.name.as_str());
        let is_secure = cached.as_ref().map(|n| n.is_secure).unwrap_or(false);
        let ctx = ActionContext {
            action_kind: "act",
            fingerprint: format!("act:{token}:{action}:{}", text.as_deref().unwrap_or("")),
            target_label: label,
            target_is_secure: is_secure,
            text_payload: text.as_deref(),
            is_terminal_app: false,
            is_enter_key: false,
            recent_terminal_text: None,
            force_borrow: false,
        };
        let planned = json!({
            "planned_action": "act",
            "ladder_rung": "L1_semantic_background",
            "token": token,
            "action": action,
            "text_len": text.as_ref().map(|t| t.len()),
            "target_element": cached,
        });
        match self.evaluate_gate(&ctx, execute, dry_run, confirm.as_deref()) {
            GateDecision::DryRun { risk, reason } => {
                let clocks = SixClocks {
                    dispatch_ms: Some(ms_since(t0)),
                    total_ms: ms_since(t0),
                    ..SixClocks::default()
                };
                self.record_telemetry("act", true, true, None, clocks.clone());
                return ApiResponse::ok_with_clocks(
                    json!({
                        "dry_run": true,
                        "risk": risk,
                        "reason": reason,
                        "plan": planned,
                    }),
                    clocks,
                );
            }
            GateDecision::RequireConfirmation {
                confirm_token,
                reason,
            } => {
                self.record_telemetry(
                    "act",
                    false,
                    false,
                    Some("CONFIRMATION_REQUIRED"),
                    SixClocks {
                        total_ms: ms_since(t0),
                        ..SixClocks::default()
                    },
                );
                return ApiResponse::confirm_required(confirm_token, reason, planned);
            }
            GateDecision::Blocked { code, message } => {
                self.record_telemetry(
                    "act",
                    false,
                    false,
                    Some(&code),
                    SixClocks {
                        total_ms: ms_since(t0),
                        ..SixClocks::default()
                    },
                );
                return ApiResponse::err(code, message, false);
            }
            GateDecision::Execute => {}
        }

        let req_id = self.alloc_req_id();
        let (tx, rx) = oneshot::channel();
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ax_action_waiters
            .insert(req_id, tx);

        let t_dispatch = Instant::now();
        if let Err(e) = self
            .session
            .send_control(&ControlMessage::AxActionRequest {
                request_id: req_id,
                token: token.clone(),
                action: action.clone(),
                text,
            })
            .await
        {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ax_action_waiters
                .remove(&req_id);
            return ApiResponse::err("SEND_FAILED", e.to_string(), true);
        }

        match tokio::time::timeout(Duration::from_secs(5), rx).await {
            Ok(Ok(AxActionReply::Result {
                ok,
                error_code,
                message,
                retryable,
            })) => {
                let clocks = SixClocks {
                    dispatch_ms: Some(ms_since(t_dispatch)),
                    total_ms: ms_since(t0),
                    ..SixClocks::default()
                };
                self.record_telemetry("act", false, ok, error_code.as_deref(), clocks.clone());
                if ok {
                    ApiResponse::ok_with_clocks(
                        json!({
                            "executed": true,
                            "ladder_rung": "L1_semantic_background",
                            "token": token,
                            "action": action,
                        }),
                        clocks,
                    )
                } else {
                    ApiResponse::err(
                        error_code.unwrap_or_else(|| "AX_ACTION_FAILED".into()),
                        message,
                        retryable,
                    )
                }
            }
            Ok(Ok(AxActionReply::Error {
                code,
                message,
                retryable,
            })) => {
                self.record_telemetry(
                    "act",
                    false,
                    false,
                    Some(&code),
                    SixClocks {
                        total_ms: ms_since(t0),
                        ..SixClocks::default()
                    },
                );
                ApiResponse::err(code, message, retryable)
            }
            _ => {
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .ax_action_waiters
                    .remove(&req_id);
                ApiResponse::err("TIMEOUT", "timed out waiting for AxActionResponse", true)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn click(
        &self,
        x: f64,
        y: f64,
        coord_space: CoordSpace,
        button_str: &str,
        double: bool,
        ladder: &str,
        force_borrow: bool,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        let (dw, dh, active_display) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (
                st.display_width,
                st.display_height,
                st.active_display_id.clone(),
            )
        };
        let (x_norm, y_norm) = match to_wire_norm(x, y, coord_space, dw, dh) {
            Ok(v) => v,
            Err(e) => return ApiResponse::err("INVALID_COORDS", e, false),
        };
        let button = match parse_mouse_button(button_str) {
            Ok(b) => b,
            Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
        };
        let hit_node = self.lookup_cached_node_at_point(x_norm, y_norm);
        let (x1000, y1000) = wire_norm_to_norm1000(x_norm, y_norm);

        let ctx = ActionContext {
            action_kind: "click",
            fingerprint: format!(
                "click:{x1000}:{y1000}:{button_str}:{double}:{ladder}:{force_borrow}"
            ),
            target_label: hit_node.as_ref().map(|n| n.name.as_str()),
            target_is_secure: hit_node.as_ref().map(|n| n.is_secure).unwrap_or(false),
            text_payload: None,
            is_terminal_app: false,
            is_enter_key: false,
            recent_terminal_text: None,
            force_borrow,
        };
        let planned = json!({
            "planned_action": "click",
            "x_norm": x_norm,
            "y_norm": y_norm,
            "x_1000": x1000,
            "y_1000": y1000,
            "button": button_str,
            "double": double,
            "ladder": ladder,
            "active_display_id": active_display,
            "force_borrow": force_borrow,
            "target_element": hit_node,
        });
        match self.evaluate_gate(&ctx, execute, dry_run, confirm.as_deref()) {
            GateDecision::DryRun { risk, reason } => {
                let clocks = SixClocks {
                    dispatch_ms: Some(ms_since(t0)),
                    total_ms: ms_since(t0),
                    ..SixClocks::default()
                };
                self.record_telemetry("click", true, true, None, clocks.clone());
                return ApiResponse::ok_with_clocks(
                    json!({ "dry_run": true, "risk": risk, "reason": reason, "plan": planned }),
                    clocks,
                );
            }
            GateDecision::RequireConfirmation {
                confirm_token,
                reason,
            } => {
                self.record_telemetry(
                    "click",
                    false,
                    false,
                    Some("CONFIRMATION_REQUIRED"),
                    SixClocks {
                        total_ms: ms_since(t0),
                        ..SixClocks::default()
                    },
                );
                return ApiResponse::confirm_required(confirm_token, reason, planned);
            }
            GateDecision::Blocked { code, message } => {
                return ApiResponse::err(code, message, false);
            }
            GateDecision::Execute => {}
        }

        let t_dispatch = Instant::now();
        let ladder_norm = ladder.trim().to_ascii_lowercase();

        if ladder_norm == "semantic" {
            let since = Instant::now();
            if let Err(e) = self
                .session
                .send_control(&ControlMessage::Input(InputEvent::SemanticTap {
                    x_norm,
                    y_norm,
                }))
                .await
            {
                return ApiResponse::err("SEND_FAILED", e.to_string(), true);
            }
            if let Some(rej) = self.check_recent_host_rejection(since).await {
                return rej;
            }
            let clocks = SixClocks {
                dispatch_ms: Some(ms_since(t_dispatch)),
                total_ms: ms_since(t0),
                ..SixClocks::default()
            };
            self.record_telemetry("click", false, true, None, clocks.clone());
            return ApiResponse::ok_with_clocks(
                json!({
                    "executed": true,
                    "ladder_rung": "L1_semantic_tap",
                    "x_1000": x1000,
                    "y_1000": y1000,
                }),
                clocks,
            );
        }

        if ladder_norm == "auto"
            && button == MouseButton::Left
            && !double
            && !force_borrow
            && let Some(ref node) = hit_node
            && !node.is_secure
            && node.actions.iter().any(|a| a == "AXPress")
        {
            let req_id = self.alloc_req_id();
            let (tx, rx) = oneshot::channel();
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ax_action_waiters
                .insert(req_id, tx);
            if self
                .session
                .send_control(&ControlMessage::AxActionRequest {
                    request_id: req_id,
                    token: node.token.clone(),
                    action: "press".into(),
                    text: None,
                })
                .await
                .is_ok()
                && let Ok(Ok(AxActionReply::Result { ok: true, .. })) =
                    tokio::time::timeout(Duration::from_millis(600), rx).await
            {
                let clocks = SixClocks {
                    dispatch_ms: Some(ms_since(t_dispatch)),
                    total_ms: ms_since(t0),
                    ..SixClocks::default()
                };
                self.record_telemetry("click", false, true, None, clocks.clone());
                return ApiResponse::ok_with_clocks(
                    json!({
                        "executed": true,
                        "ladder_rung": "L1_semantic_background",
                        "token": node.token,
                        "x_1000": x1000,
                        "y_1000": y1000,
                    }),
                    clocks,
                );
            }
        }

        let since = Instant::now();
        let rung = if force_borrow {
            if let Err(e) = self
                .session
                .send_control(&ControlMessage::Input(InputEvent::ConfirmFocusBorrow {
                    x_norm,
                    y_norm,
                    button,
                }))
                .await
            {
                return ApiResponse::err("SEND_FAILED", e.to_string(), true);
            }
            "L3_focus_borrow"
        } else {
            let clicks = if double { 2 } else { 1 };
            for i in 0..clicks {
                for down in [true, false] {
                    if let Err(e) = self
                        .session
                        .send_control(&ControlMessage::Input(InputEvent::PointerButton {
                            x_norm,
                            y_norm,
                            button,
                            down,
                            use_current_pos: false,
                        }))
                        .await
                    {
                        return ApiResponse::err("SEND_FAILED", e.to_string(), true);
                    }
                }
                if i + 1 < clicks {
                    tokio::time::sleep(Duration::from_millis(35)).await;
                }
            }
            if active_display == "virtual" {
                "L2_virtual_sandbox"
            } else {
                "L3_primary_display"
            }
        };

        if let Some(rej) = self.check_recent_host_rejection(since).await {
            self.record_telemetry(
                "click",
                false,
                false,
                rej.error.as_ref().map(|e| e.code.as_str()),
                SixClocks {
                    dispatch_ms: Some(ms_since(t_dispatch)),
                    total_ms: ms_since(t0),
                    ..SixClocks::default()
                },
            );
            return rej;
        }

        let clocks = SixClocks {
            dispatch_ms: Some(ms_since(t_dispatch)),
            total_ms: ms_since(t0),
            ..SixClocks::default()
        };
        self.record_telemetry("click", false, true, None, clocks.clone());
        ApiResponse::ok_with_clocks(
            json!({
                "executed": true,
                "ladder_rung": rung,
                "x_1000": x1000,
                "y_1000": y1000,
                "button": button_str,
                "double": double,
            }),
            clocks,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn drag(
        &self,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        coord_space: CoordSpace,
        button_str: &str,
        steps: u8,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        let (dw, dh) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (st.display_width, st.display_height)
        };
        let (nx1, ny1) = match to_wire_norm(x1, y1, coord_space, dw, dh) {
            Ok(v) => v,
            Err(e) => return ApiResponse::err("INVALID_COORDS", e, false),
        };
        let (nx2, ny2) = match to_wire_norm(x2, y2, coord_space, dw, dh) {
            Ok(v) => v,
            Err(e) => return ApiResponse::err("INVALID_COORDS", e, false),
        };
        let button = match parse_mouse_button(button_str) {
            Ok(b) => b,
            Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
        };
        let p1 = wire_norm_to_norm1000(nx1, ny1);
        let p2 = wire_norm_to_norm1000(nx2, ny2);
        let ctx = ActionContext {
            action_kind: "drag",
            fingerprint: format!("drag:{}:{}:{}:{}:{button_str}", p1.0, p1.1, p2.0, p2.1),
            target_label: None,
            target_is_secure: false,
            text_payload: None,
            is_terminal_app: false,
            is_enter_key: false,
            recent_terminal_text: None,
            force_borrow: false,
        };
        let planned = json!({
            "planned_action": "drag",
            "from_1000": [p1.0, p1.1],
            "to_1000": [p2.0, p2.1],
            "button": button_str,
            "steps": steps.clamp(2, 30),
        });
        match self.evaluate_gate(&ctx, execute, dry_run, confirm.as_deref()) {
            GateDecision::DryRun { risk, reason } => {
                return ApiResponse::ok(
                    json!({ "dry_run": true, "risk": risk, "reason": reason, "plan": planned }),
                );
            }
            GateDecision::RequireConfirmation {
                confirm_token,
                reason,
            } => return ApiResponse::confirm_required(confirm_token, reason, planned),
            GateDecision::Blocked { code, message } => {
                return ApiResponse::err(code, message, false);
            }
            GateDecision::Execute => {}
        }

        let t_dispatch = Instant::now();
        let since = Instant::now();
        let count = steps.clamp(2, 30);
        if let Err(e) = self
            .session
            .send_control(&ControlMessage::Input(InputEvent::PointerButton {
                x_norm: nx1,
                y_norm: ny1,
                button,
                down: true,
                use_current_pos: false,
            }))
            .await
        {
            return ApiResponse::err("SEND_FAILED", e.to_string(), true);
        }
        for i in 1..=count {
            let frac = f32::from(i) / f32::from(count);
            let cx = nx1 + (nx2 - nx1) * frac;
            let cy = ny1 + (ny2 - ny1) * frac;
            let _ = self
                .session
                .send_control(&ControlMessage::Input(InputEvent::PointerMove {
                    x_norm: cx,
                    y_norm: cy,
                }))
                .await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let _ = self
            .session
            .send_control(&ControlMessage::Input(InputEvent::PointerButton {
                x_norm: nx2,
                y_norm: ny2,
                button,
                down: false,
                use_current_pos: false,
            }))
            .await;

        if let Some(rej) = self.check_recent_host_rejection(since).await {
            return rej;
        }
        let clocks = SixClocks {
            dispatch_ms: Some(ms_since(t_dispatch)),
            total_ms: ms_since(t0),
            ..SixClocks::default()
        };
        self.record_telemetry("drag", false, true, None, clocks.clone());
        ApiResponse::ok_with_clocks(
            json!({ "executed": true, "from_1000": [p1.0, p1.1], "to_1000": [p2.0, p2.1] }),
            clocks,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn scroll(
        &self,
        x: f64,
        y: f64,
        dx: f32,
        dy: f32,
        coord_space: CoordSpace,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        let (dw, dh) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (st.display_width, st.display_height)
        };
        let (x_norm, y_norm) = match to_wire_norm(x, y, coord_space, dw, dh) {
            Ok(v) => v,
            Err(e) => return ApiResponse::err("INVALID_COORDS", e, false),
        };
        let ctx = ActionContext {
            action_kind: "scroll",
            fingerprint: format!("scroll:{x_norm:.3}:{y_norm:.3}:{dx:.1}:{dy:.1}"),
            target_label: None,
            target_is_secure: false,
            text_payload: None,
            is_terminal_app: false,
            is_enter_key: false,
            recent_terminal_text: None,
            force_borrow: false,
        };
        let planned = json!({ "planned_action": "scroll", "x_norm": x_norm, "y_norm": y_norm, "dx": dx, "dy": dy });
        match self.evaluate_gate(&ctx, execute, dry_run, confirm.as_deref()) {
            GateDecision::DryRun { risk, reason } => {
                return ApiResponse::ok(
                    json!({ "dry_run": true, "risk": risk, "reason": reason, "plan": planned }),
                );
            }
            GateDecision::RequireConfirmation {
                confirm_token,
                reason,
            } => return ApiResponse::confirm_required(confirm_token, reason, planned),
            GateDecision::Blocked { code, message } => {
                return ApiResponse::err(code, message, false);
            }
            GateDecision::Execute => {}
        }

        let t_dispatch = Instant::now();
        let since = Instant::now();
        for (phase, sx, sy) in [
            (ScrollPhase::Began, dx, dy),
            (ScrollPhase::Changed, dx, dy),
            (ScrollPhase::Ended, 0.0, 0.0),
        ] {
            if let Err(e) = self
                .session
                .send_control(&ControlMessage::Input(InputEvent::Scroll {
                    x_norm,
                    y_norm,
                    dx: sx,
                    dy: sy,
                    phase,
                }))
                .await
            {
                return ApiResponse::err("SEND_FAILED", e.to_string(), true);
            }
        }
        if let Some(rej) = self.check_recent_host_rejection(since).await {
            return rej;
        }
        let clocks = SixClocks {
            dispatch_ms: Some(ms_since(t_dispatch)),
            total_ms: ms_since(t0),
            ..SixClocks::default()
        };
        self.record_telemetry("scroll", false, true, None, clocks.clone());
        ApiResponse::ok_with_clocks(json!({ "executed": true, "dx": dx, "dy": dy }), clocks)
    }

    pub async fn type_text(
        &self,
        text: String,
        multiline_paste: bool,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        let (is_terminal, focused_secure) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let is_term = st
                .active_app
                .as_ref()
                .map(|a| a.is_terminal)
                .unwrap_or(false);
            let sec = st
                .last_ax_tree
                .as_ref()
                .map(|t| t.elements.iter().any(|e| e.focused && e.is_secure))
                .unwrap_or(false);
            (is_term, sec)
        };
        let ctx = ActionContext {
            action_kind: "type",
            fingerprint: format!("type:{}:{multiline_paste}", sha256_short(&text)),
            target_label: None,
            target_is_secure: focused_secure,
            text_payload: Some(&text),
            is_terminal_app: is_terminal,
            is_enter_key: false,
            recent_terminal_text: None,
            force_borrow: false,
        };
        let planned = json!({
            "planned_action": "type",
            "char_count": text.chars().count(),
            "bracketed_paste_if_multiline": multiline_paste,
            "auto_enter": false,
        });
        match self.evaluate_gate(&ctx, execute, dry_run, confirm.as_deref()) {
            GateDecision::DryRun { risk, reason } => {
                return ApiResponse::ok(
                    json!({ "dry_run": true, "risk": risk, "reason": reason, "plan": planned }),
                );
            }
            GateDecision::RequireConfirmation {
                confirm_token,
                reason,
            } => return ApiResponse::confirm_required(confirm_token, reason, planned),
            GateDecision::Blocked { code, message } => {
                return ApiResponse::err(code, message, false);
            }
            GateDecision::Execute => {}
        }

        let t_dispatch = Instant::now();
        let since = Instant::now();
        if let Err(e) = self
            .session
            .send_control(&ControlMessage::Input(InputEvent::TextCommit {
                text: text.clone(),
                bracketed_paste_if_multiline: multiline_paste,
            }))
            .await
        {
            return ApiResponse::err("SEND_FAILED", e.to_string(), true);
        }
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.recent_typed_text.push_str(&text);
            if st.recent_typed_text.len() > 512 {
                let keep_from = st.recent_typed_text.len() - 512;
                st.recent_typed_text = st.recent_typed_text[keep_from..].to_string();
            }
        }
        if let Some(rej) = self.check_recent_host_rejection(since).await {
            return rej;
        }
        let clocks = SixClocks {
            dispatch_ms: Some(ms_since(t_dispatch)),
            total_ms: ms_since(t0),
            ..SixClocks::default()
        };
        self.record_telemetry("type", false, true, None, clocks.clone());
        ApiResponse::ok_with_clocks(
            json!({ "executed": true, "char_count": text.chars().count() }),
            clocks,
        )
    }

    pub async fn key_combo(
        &self,
        combo: String,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        let parsed = match parse_key_combo(&combo) {
            Ok(c) => c,
            Err(e) => return ApiResponse::err("INVALID_KEY", e, false),
        };
        let (is_terminal, recent_text) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (
                st.active_app
                    .as_ref()
                    .map(|a| a.is_terminal)
                    .unwrap_or(false),
                st.recent_typed_text.clone(),
            )
        };
        let ctx = ActionContext {
            action_kind: "key",
            fingerprint: format!("key:{}", parsed.canonical),
            target_label: None,
            target_is_secure: false,
            text_payload: None,
            is_terminal_app: is_terminal,
            is_enter_key: parsed.is_enter,
            recent_terminal_text: (!recent_text.is_empty()).then_some(recent_text.as_str()),
            force_borrow: false,
        };
        let planned = json!({
            "planned_action": "key",
            "combo": parsed.canonical,
            "mac_keycode": parsed.mac_keycode,
            "modifiers": parsed.modifiers,
        });
        match self.evaluate_gate(&ctx, execute, dry_run, confirm.as_deref()) {
            GateDecision::DryRun { risk, reason } => {
                return ApiResponse::ok(
                    json!({ "dry_run": true, "risk": risk, "reason": reason, "plan": planned }),
                );
            }
            GateDecision::RequireConfirmation {
                confirm_token,
                reason,
            } => return ApiResponse::confirm_required(confirm_token, reason, planned),
            GateDecision::Blocked { code, message } => {
                return ApiResponse::err(code, message, false);
            }
            GateDecision::Execute => {}
        }

        let t_dispatch = Instant::now();
        let since = Instant::now();
        for down in [true, false] {
            if let Err(e) = self
                .session
                .send_control(&ControlMessage::Input(InputEvent::Key {
                    mac_keycode: parsed.mac_keycode,
                    modifiers: parsed.modifiers,
                    down,
                }))
                .await
            {
                return ApiResponse::err("SEND_FAILED", e.to_string(), true);
            }
        }
        if parsed.is_enter {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .recent_typed_text
                .clear();
        }
        if let Some(rej) = self.check_recent_host_rejection(since).await {
            return rej;
        }
        let clocks = SixClocks {
            dispatch_ms: Some(ms_since(t_dispatch)),
            total_ms: ms_since(t0),
            ..SixClocks::default()
        };
        self.record_telemetry("key", false, true, None, clocks.clone());
        ApiResponse::ok_with_clocks(
            json!({ "executed": true, "combo": parsed.canonical }),
            clocks,
        )
    }

    pub async fn instant(
        &self,
        command: String,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        let Some(cmd) = InstantCommand::match_deterministic(&command) else {
            return ApiResponse::err(
                "UNKNOWN_INSTANT_COMMAND",
                format!("No deterministic 1ms instant rule matched '{command}'"),
                false,
            );
        };
        let host_os = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .host_os
            .clone();
        let wire_msgs = cmd.to_wire_messages(&host_os);
        let ctx = ActionContext {
            action_kind: "instant",
            fingerprint: format!("instant:{}", cmd.canonical_name()),
            target_label: None,
            target_is_secure: false,
            text_payload: None,
            is_terminal_app: false,
            is_enter_key: false,
            recent_terminal_text: None,
            force_borrow: false,
        };
        let planned = json!({
            "planned_action": "instant",
            "command": cmd.canonical_name(),
            "host_os": host_os,
            "wire_message_count": wire_msgs.len(),
        });
        match self.evaluate_gate(&ctx, execute, dry_run, confirm.as_deref()) {
            GateDecision::DryRun { risk, reason } => {
                let clocks = SixClocks {
                    dispatch_ms: Some(ms_since(t0)),
                    total_ms: ms_since(t0),
                    ..SixClocks::default()
                };
                self.record_telemetry("instant", true, true, None, clocks.clone());
                return ApiResponse::ok_with_clocks(
                    json!({ "dry_run": true, "risk": risk, "reason": reason, "plan": planned }),
                    clocks,
                );
            }
            GateDecision::RequireConfirmation {
                confirm_token,
                reason,
            } => return ApiResponse::confirm_required(confirm_token, reason, planned),
            GateDecision::Blocked { code, message } => {
                return ApiResponse::err(code, message, false);
            }
            GateDecision::Execute => {}
        }

        let t_dispatch = Instant::now();
        let since = Instant::now();
        for msg in &wire_msgs {
            if let Err(e) = self.session.send_control(msg).await {
                return ApiResponse::err("SEND_FAILED", e.to_string(), true);
            }
        }
        let dispatch_ms = ms_since(t_dispatch);
        if let Some(rej) = self.check_recent_host_rejection(since).await {
            return rej;
        }
        let clocks = SixClocks {
            dispatch_ms: Some(dispatch_ms),
            total_ms: ms_since(t0),
            ..SixClocks::default()
        };
        self.record_telemetry("instant", false, true, None, clocks.clone());
        ApiResponse::ok_with_clocks(
            json!({
                "executed": true,
                "command": cmd.canonical_name(),
                "wire_message_count": wire_msgs.len(),
            }),
            clocks,
        )
    }

    pub async fn window_op(
        &self,
        op: &str,
        mut window_id: Option<u32>,
        app: Option<String>,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        let norm_op = op.trim().to_ascii_lowercase();
        if window_id.is_none()
            && matches!(norm_op.as_str(), "pull" | "focus" | "return")
            && let Some(ref app_name) = app
        {
            match self
                .resolve_window_id_from_app(app_name, norm_op == "return")
                .await
            {
                Ok(id) => window_id = Some(id),
                Err(err) => return *err,
            }
        }
        let msg = match norm_op.as_str() {
            "pull" => match window_id {
                Some(id) => ControlMessage::PullWindow { window_id: id },
                None => {
                    return ApiResponse::err(
                        "INVALID_ARG",
                        "window pull requires <window_id>",
                        false,
                    );
                }
            },
            "focus" => match window_id {
                Some(id) => ControlMessage::FocusWindow { window_id: id },
                None => {
                    return ApiResponse::err(
                        "INVALID_ARG",
                        "window focus requires <window_id>",
                        false,
                    );
                }
            },
            "return" => match window_id {
                Some(id) => ControlMessage::ReturnWindow { window_id: id },
                None => {
                    return ApiResponse::err(
                        "INVALID_ARG",
                        "window return requires <window_id> or --app",
                        false,
                    );
                }
            },
            "return-all" | "return_all" => ControlMessage::ReturnAllWindows,
            other => {
                return ApiResponse::err(
                    "INVALID_ARG",
                    format!(
                        "unknown window op '{other}' (expected pull|focus|return|return-all|move)"
                    ),
                    false,
                );
            }
        };
        let ctx = ActionContext {
            action_kind: "window",
            fingerprint: format!("window:{op}:{window_id:?}:{app:?}"),
            target_label: app.as_deref(),
            target_is_secure: false,
            text_payload: None,
            is_terminal_app: false,
            is_enter_key: false,
            recent_terminal_text: None,
            force_borrow: false,
        };
        let planned =
            json!({ "planned_action": "window", "op": op, "window_id": window_id, "app": app });
        match self.evaluate_gate(&ctx, execute, dry_run, confirm.as_deref()) {
            GateDecision::DryRun { risk, reason } => {
                return ApiResponse::ok(
                    json!({ "dry_run": true, "risk": risk, "reason": reason, "plan": planned }),
                );
            }
            GateDecision::RequireConfirmation {
                confirm_token,
                reason,
            } => return ApiResponse::confirm_required(confirm_token, reason, planned),
            GateDecision::Blocked { code, message } => {
                return ApiResponse::err(code, message, false);
            }
            GateDecision::Execute => {}
        }

        let since = Instant::now();
        if let Err(e) = self.session.send_control(&msg).await {
            return ApiResponse::err("SEND_FAILED", e.to_string(), true);
        }
        if let Some(rej) = self.check_recent_host_rejection(since).await {
            return rej;
        }
        let clocks = SixClocks {
            dispatch_ms: Some(ms_since(t0)),
            total_ms: ms_since(t0),
            ..SixClocks::default()
        };
        self.record_telemetry("window", false, true, None, clocks.clone());
        ApiResponse::ok_with_clocks(
            json!({ "executed": true, "op": op, "window_id": window_id, "app": app }),
            clocks,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn move_window_to_display(
        &self,
        window_id: Option<u32>,
        app: Option<String>,
        target_display: String,
        fit: bool,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        let target_display = target_display.trim().to_string();
        if target_display.is_empty() {
            return ApiResponse::err(
                "INVALID_ARG",
                "target_display must not be empty (expected virtual|primary|physical:<id>)",
                false,
            );
        }
        let wid = match (window_id, app.as_deref()) {
            (Some(id), _) => id,
            (None, Some(app_name)) => {
                match self.resolve_window_id_from_app(app_name, false).await {
                    Ok(id) => id,
                    Err(err) => return *err,
                }
            }
            (None, None) => {
                return ApiResponse::err(
                    "INVALID_ARG",
                    "move_window requires window_id or app",
                    false,
                );
            }
        };

        let ctx = ActionContext {
            action_kind: "window",
            fingerprint: format!("move_window:{wid}:{target_display}:{fit}"),
            target_label: app.as_deref(),
            target_is_secure: false,
            text_payload: None,
            is_terminal_app: false,
            is_enter_key: false,
            recent_terminal_text: None,
            force_borrow: false,
        };
        let planned = json!({
            "planned_action": "move_window_to_display",
            "window_id": wid,
            "app": app,
            "target_display": target_display,
            "fit": fit,
        });
        match self.evaluate_gate(&ctx, execute, dry_run, confirm.as_deref()) {
            GateDecision::DryRun { risk, reason } => {
                return ApiResponse::ok(
                    json!({ "dry_run": true, "risk": risk, "reason": reason, "plan": planned }),
                );
            }
            GateDecision::RequireConfirmation {
                confirm_token,
                reason,
            } => return ApiResponse::confirm_required(confirm_token, reason, planned),
            GateDecision::Blocked { code, message } => {
                return ApiResponse::err(code, message, false);
            }
            GateDecision::Execute => {}
        }

        let req_id = self.alloc_req_id();
        let (tx, rx) = oneshot::channel();
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ax_action_waiters
            .insert(req_id, tx);

        let t_dispatch = Instant::now();
        if let Err(e) = self
            .session
            .send_control(&ControlMessage::MoveWindowToDisplay {
                request_id: req_id,
                window_id: wid,
                target_display: target_display.clone(),
                fit_to_display: fit,
            })
            .await
        {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ax_action_waiters
                .remove(&req_id);
            return ApiResponse::err("SEND_FAILED", e.to_string(), true);
        }

        match tokio::time::timeout(Duration::from_secs(5), rx).await {
            Ok(Ok(AxActionReply::Result {
                ok,
                error_code,
                message,
                retryable,
            })) => {
                let clocks = SixClocks {
                    dispatch_ms: Some(ms_since(t_dispatch)),
                    total_ms: ms_since(t0),
                    ..SixClocks::default()
                };
                self.record_telemetry(
                    "move_window",
                    false,
                    ok,
                    error_code.as_deref(),
                    clocks.clone(),
                );
                if ok {
                    ApiResponse::ok_with_clocks(
                        json!({
                            "executed": true,
                            "window_id": wid,
                            "target_display": target_display,
                            "fit": fit,
                            "message": message,
                        }),
                        clocks,
                    )
                } else {
                    ApiResponse::err(
                        error_code.unwrap_or_else(|| "MOVE_WINDOW_FAILED".into()),
                        message,
                        retryable,
                    )
                }
            }
            Ok(Ok(AxActionReply::Error {
                code,
                message,
                retryable,
            })) => {
                self.record_telemetry(
                    "move_window",
                    false,
                    false,
                    Some(&code),
                    SixClocks {
                        total_ms: ms_since(t0),
                        ..SixClocks::default()
                    },
                );
                ApiResponse::err(code, message, retryable)
            }
            _ => {
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .ax_action_waiters
                    .remove(&req_id);
                ApiResponse::err(
                    "TIMEOUT",
                    "timed out waiting for MoveWindowToDisplay response",
                    true,
                )
            }
        }
    }

    pub async fn display_target(
        &self,
        target: String,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        let ctx = ActionContext {
            action_kind: "display",
            fingerprint: format!("display:{target}"),
            target_label: None,
            target_is_secure: false,
            text_payload: None,
            is_terminal_app: false,
            is_enter_key: false,
            recent_terminal_text: None,
            force_borrow: false,
        };
        let planned = json!({ "planned_action": "display", "target": target });
        match self.evaluate_gate(&ctx, execute, dry_run, confirm.as_deref()) {
            GateDecision::DryRun { risk, reason } => {
                return ApiResponse::ok(
                    json!({ "dry_run": true, "risk": risk, "reason": reason, "plan": planned }),
                );
            }
            GateDecision::RequireConfirmation {
                confirm_token,
                reason,
            } => return ApiResponse::confirm_required(confirm_token, reason, planned),
            GateDecision::Blocked { code, message } => {
                return ApiResponse::err(code, message, false);
            }
            GateDecision::Execute => {}
        }

        let since = Instant::now();
        if let Err(e) = self
            .session
            .send_control(&ControlMessage::DisplayTargetControl {
                target: target.clone(),
            })
            .await
        {
            return ApiResponse::err("SEND_FAILED", e.to_string(), true);
        }
        if let Some(rej) = self.check_recent_host_rejection(since).await {
            return rej;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
        let active = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_display_id
            .clone();
        let clocks = SixClocks {
            dispatch_ms: Some(ms_since(t0)),
            total_ms: ms_since(t0),
            ..SixClocks::default()
        };
        self.record_telemetry("display", false, true, None, clocks.clone());
        ApiResponse::ok_with_clocks(
            json!({ "executed": true, "requested_target": target, "active_display_id": active }),
            clocks,
        )
    }

    pub fn clip_get(&self) -> ApiResponse {
        self.touch_activity();
        let text = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_clipboard
            .clone();
        ApiResponse::ok(json!({ "text": text }))
    }

    pub async fn clip_set(
        &self,
        text: String,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        let ctx = ActionContext {
            action_kind: "clip_set",
            fingerprint: format!("clip_set:{}", sha256_short(&text)),
            target_label: None,
            target_is_secure: false,
            text_payload: None,
            is_terminal_app: false,
            is_enter_key: false,
            recent_terminal_text: None,
            force_borrow: false,
        };
        let planned = json!({ "planned_action": "clip_set", "char_count": text.chars().count() });
        match self.evaluate_gate(&ctx, execute, dry_run, confirm.as_deref()) {
            GateDecision::DryRun { risk, reason } => {
                return ApiResponse::ok(
                    json!({ "dry_run": true, "risk": risk, "reason": reason, "plan": planned }),
                );
            }
            GateDecision::RequireConfirmation {
                confirm_token,
                reason,
            } => return ApiResponse::confirm_required(confirm_token, reason, planned),
            GateDecision::Blocked { code, message } => {
                return ApiResponse::err(code, message, false);
            }
            GateDecision::Execute => {}
        }

        let since = Instant::now();
        if let Err(e) = self
            .session
            .send_control(&ControlMessage::ClipboardPush { text: text.clone() })
            .await
        {
            return ApiResponse::err("SEND_FAILED", e.to_string(), true);
        }
        if let Some(rej) = self.check_recent_host_rejection(since).await {
            return rej;
        }
        let clocks = SixClocks {
            dispatch_ms: Some(ms_since(t0)),
            total_ms: ms_since(t0),
            ..SixClocks::default()
        };
        ApiResponse::ok_with_clocks(
            json!({ "executed": true, "char_count": text.chars().count() }),
            clocks,
        )
    }

    pub async fn file_push(
        &self,
        path: PathBuf,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        if !path.is_file() {
            return ApiResponse::err(
                "FILE_NOT_FOUND",
                format!("local file does not exist: {}", path.display()),
                false,
            );
        }
        let filename = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file.bin".into());
        let meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(e) => return ApiResponse::err("IO_ERROR", e.to_string(), false),
        };
        let size_bytes = meta.len();
        let ctx = ActionContext {
            action_kind: "file_push",
            fingerprint: format!("file_push:{}:{size_bytes}", path.display()),
            target_label: None,
            target_is_secure: false,
            text_payload: None,
            is_terminal_app: false,
            is_enter_key: false,
            recent_terminal_text: None,
            force_borrow: false,
        };
        let planned = json!({
            "planned_action": "file_push",
            "filename": filename,
            "size_bytes": size_bytes,
            "path": path.display().to_string(),
        });
        match self.evaluate_gate(&ctx, execute, dry_run, confirm.as_deref()) {
            GateDecision::DryRun { risk, reason } => {
                return ApiResponse::ok(
                    json!({ "dry_run": true, "risk": risk, "reason": reason, "plan": planned }),
                );
            }
            GateDecision::RequireConfirmation {
                confirm_token,
                reason,
            } => return ApiResponse::confirm_required(confirm_token, reason, planned),
            GateDecision::Blocked { code, message } => {
                return ApiResponse::err(code, message, false);
            }
            GateDecision::Execute => {}
        }

        let sha256_hex = match compute_file_sha256(&path) {
            Ok(h) => h,
            Err(e) => return ApiResponse::err("IO_ERROR", e.to_string(), false),
        };
        let transfer_id = self.next_transfer_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .file_response_waiters
            .insert(transfer_id, tx);

        if let Err(e) = self
            .session
            .send_control(&ControlMessage::FileOffer {
                transfer_id,
                filename: filename.clone(),
                size_bytes,
                sha256_hex: sha256_hex.clone(),
            })
            .await
        {
            return ApiResponse::err("SEND_FAILED", e.to_string(), true);
        }

        match tokio::time::timeout(Duration::from_secs(5), rx).await {
            Ok(Ok((true, _))) => {}
            Ok(Ok((false, reason))) => {
                return ApiResponse::err(
                    "FILE_REJECTED",
                    format!("host rejected FileOffer: {reason}"),
                    false,
                );
            }
            _ => {
                return ApiResponse::err("TIMEOUT", "timed out waiting for FileResponse", true);
            }
        }

        match self.session.send_file_stream(transfer_id, &path).await {
            Ok((sent_bytes, sent_sha)) => {
                let _ = self
                    .session
                    .send_control(&ControlMessage::FileProgress {
                        transfer_id,
                        bytes_done: sent_bytes,
                        total_bytes: size_bytes,
                        done: true,
                        error: String::new(),
                    })
                    .await;
                let clocks = SixClocks {
                    transport_ms: Some(ms_since(t0)),
                    total_ms: ms_since(t0),
                    ..SixClocks::default()
                };
                self.record_telemetry("file_push", false, true, None, clocks.clone());
                ApiResponse::ok_with_clocks(
                    json!({
                        "executed": true,
                        "transfer_id": transfer_id,
                        "filename": filename,
                        "bytes_sent": sent_bytes,
                        "sha256": sent_sha,
                    }),
                    clocks,
                )
            }
            Err(e) => ApiResponse::err("FILE_TRANSFER_FAILED", e.to_string(), true),
        }
    }

    pub async fn run_steps(
        &self,
        steps: Vec<StepSpec>,
        observe_end: bool,
        out_path: Option<PathBuf>,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        let mut results = Vec::with_capacity(steps.len());
        let mut failed_error = None;

        for (idx, step) in steps.into_iter().enumerate() {
            let step_resp = match step.action.trim().to_ascii_lowercase().as_str() {
                "wait" => {
                    let ms = step.wait_ms.unwrap_or(150).min(10_000);
                    if !dry_run && (self.mode == ExecutionMode::Live || execute) {
                        tokio::time::sleep(Duration::from_millis(ms)).await;
                    }
                    ApiResponse::ok(json!({ "waited_ms": ms }))
                }
                "act" => {
                    let Some(tok) = step.token else {
                        failed_error = Some((
                            "INVALID_ARG".into(),
                            format!("step {idx}: act requires token"),
                            false,
                        ));
                        break;
                    };
                    self.act(
                        tok,
                        step.ax_action.unwrap_or_else(|| "press".into()),
                        step.text,
                        execute,
                        dry_run,
                        confirm.clone(),
                    )
                    .await
                }
                "click" => {
                    let (Some(x), Some(y)) = (step.x, step.y) else {
                        failed_error = Some((
                            "INVALID_ARG".into(),
                            format!("step {idx}: click requires x and y"),
                            false,
                        ));
                        break;
                    };
                    self.click(
                        x,
                        y,
                        step.coord_space.unwrap_or_default(),
                        step.button.as_deref().unwrap_or("left"),
                        step.double.unwrap_or(false),
                        step.ladder.as_deref().unwrap_or("auto"),
                        step.force_borrow.unwrap_or(false),
                        execute,
                        dry_run,
                        confirm.clone(),
                    )
                    .await
                }
                "drag" => {
                    let (Some(x1), Some(y1), Some(x2), Some(y2)) =
                        (step.x, step.y, step.x2, step.y2)
                    else {
                        failed_error = Some((
                            "INVALID_ARG".into(),
                            format!("step {idx}: drag requires x,y,x2,y2"),
                            false,
                        ));
                        break;
                    };
                    self.drag(
                        x1,
                        y1,
                        x2,
                        y2,
                        step.coord_space.unwrap_or_default(),
                        step.button.as_deref().unwrap_or("left"),
                        8,
                        execute,
                        dry_run,
                        confirm.clone(),
                    )
                    .await
                }
                "scroll" => {
                    self.scroll(
                        step.x.unwrap_or(500.0),
                        step.y.unwrap_or(500.0),
                        step.dx.unwrap_or(0.0),
                        step.dy.unwrap_or(-240.0),
                        step.coord_space.unwrap_or_default(),
                        execute,
                        dry_run,
                        confirm.clone(),
                    )
                    .await
                }
                "type" => {
                    self.type_text(
                        step.text.unwrap_or_default(),
                        true,
                        execute,
                        dry_run,
                        confirm.clone(),
                    )
                    .await
                }
                "key" => {
                    self.key_combo(
                        step.combo.unwrap_or_default(),
                        execute,
                        dry_run,
                        confirm.clone(),
                    )
                    .await
                }
                "instant" => {
                    self.instant(
                        step.command.unwrap_or_default(),
                        execute,
                        dry_run,
                        confirm.clone(),
                    )
                    .await
                }
                "window" => {
                    self.window_op(
                        step.command.as_deref().unwrap_or("focus"),
                        step.window_id,
                        None,
                        execute,
                        dry_run,
                        confirm.clone(),
                    )
                    .await
                }
                "display" => {
                    self.display_target(
                        step.display.unwrap_or_else(|| "virtual".into()),
                        execute,
                        dry_run,
                        confirm.clone(),
                    )
                    .await
                }
                other => {
                    failed_error = Some((
                        "INVALID_ARG".into(),
                        format!("step {idx}: unknown action '{other}'"),
                        false,
                    ));
                    break;
                }
            };

            let step_ok = step_resp.ok;
            results.push(json!({
                "index": idx,
                "ok": step_ok,
                "data": step_resp.data,
                "error": step_resp.error,
            }));
            if !step_ok {
                if let Some(err) = step_resp.error {
                    failed_error = Some((err.code, err.message, err.retryable));
                }
                break;
            }
        }

        let t_verify = Instant::now();
        let end_observation = if observe_end && failed_error.is_none() {
            let obs = self
                .state_observe(out_path, None, None, 1280, 5, 120, StillFormat::Jpeg, false)
                .await;
            obs.data
        } else {
            None
        };
        let verify_ms = observe_end.then(|| ms_since(t_verify));

        let clocks = SixClocks {
            verify_ms,
            total_ms: ms_since(t0),
            ..SixClocks::default()
        };

        if let Some((code, message, retryable)) = failed_error {
            self.record_telemetry("run_steps", dry_run, false, Some(&code), clocks.clone());
            return ApiResponse {
                ok: false,
                data: Some(json!({ "steps": results })),
                error: Some(crate::core::ApiErrorBody {
                    code,
                    message,
                    retryable,
                    confirm_token: results
                        .last()
                        .and_then(|v| v.pointer("/error/confirm_token"))
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                }),
                clocks: Some(clocks),
            };
        }

        self.record_telemetry("run_steps", dry_run, true, None, clocks.clone());
        ApiResponse::ok_with_clocks(
            json!({
                "steps": results,
                "observation": end_observation,
            }),
            clocks,
        )
    }

    /// Sends read-only Guide overlay annotations (`ControlMessage::GuideOverlay`, discriminant 53).
    /// Always allowed without modifying input state ("point without clicking").
    pub async fn guide(
        &self,
        annotations: Vec<vela_protocol::GuideAnnotation>,
        clear: bool,
    ) -> ApiResponse {
        self.touch_activity();
        let t0 = Instant::now();
        let count = annotations.len();
        if let Err(e) = self
            .session
            .send_control(&ControlMessage::GuideOverlay { annotations, clear })
            .await
        {
            return ApiResponse::err("SEND_FAILED", e.to_string(), true);
        }
        let disp_ms = ms_since(t0);
        let clocks = SixClocks {
            dispatch_ms: Some(disp_ms),
            total_ms: disp_ms,
            ..SixClocks::default()
        };
        self.record_telemetry("guide", false, true, None, clocks.clone());
        ApiResponse::ok_with_clocks(
            json!({
                "guide_sent": true,
                "clear": clear,
                "annotation_count": count,
            }),
            clocks,
        )
    }
}

fn handle_host_control(state: &Arc<Mutex<SharedState>>, msg: ControlMessage) {
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    match msg {
        ControlMessage::HelloAck {
            host_name,
            display_width,
            display_height,
            scale,
            ..
        } => {
            st.host_name = host_name;
            st.display_width = display_width;
            st.display_height = display_height;
            st.scale = scale;
            if let Some(tx) = st.hello_ack_waiter.take() {
                let _ = tx.send(Ok(()));
            }
        }
        ControlMessage::HostCapabilities { host_os, .. } => {
            if !host_os.trim().is_empty() {
                st.host_os = host_os.to_ascii_lowercase();
            }
        }
        ControlMessage::HostDisplaysUpdate {
            displays,
            active_display_id,
            virtual_supported,
        } => {
            if let Some(active) = displays.iter().find(|d| d.id == active_display_id) {
                st.display_width = active.width;
                st.display_height = active.height;
                st.scale = active.scale;
            }
            st.displays = displays;
            st.active_display_id = active_display_id;
            st.virtual_supported = virtual_supported;
        }
        ControlMessage::DisplayChanged {
            width,
            height,
            scale,
            ..
        } => {
            st.display_width = width;
            st.display_height = height;
            st.scale = scale;
        }
        ControlMessage::ActiveAppChanged {
            bundle_id,
            app_name,
            is_terminal,
        } => {
            st.active_app = Some(ActiveAppState {
                bundle_id,
                app_name,
                is_terminal,
            });
        }
        ControlMessage::FocusRequiredNotice {
            reason,
            x_norm,
            y_norm,
        } => {
            st.last_focus_notice = Some(FocusNoticeState {
                reason,
                x_norm,
                y_norm,
                at: Instant::now(),
            });
        }
        ControlMessage::WindowListResponse { windows } => {
            for tx in st.window_list_waiters.drain(..) {
                let _ = tx.send(windows.clone());
            }
        }
        ControlMessage::WindowLocationsResponse {
            request_id,
            windows,
        } => {
            if let Some(tx) = st.window_locations_waiters.remove(&request_id) {
                let _ = tx.send(Ok(windows));
            }
        }
        ControlMessage::AxInspectResponse {
            role,
            title,
            text,
            actions,
        } => {
            for tx in st.ax_inspect_waiters.drain(..) {
                let _ = tx.send((role.clone(), title.clone(), text.clone(), actions.clone()));
            }
        }
        ControlMessage::ClipboardPush { text } => {
            st.last_clipboard = text;
        }
        ControlMessage::FileResponse {
            transfer_id,
            accepted,
            reason,
        } => {
            if let Some(tx) = st.file_response_waiters.remove(&transfer_id) {
                let _ = tx.send((accepted, reason));
            }
        }
        ControlMessage::AxTreeResponse {
            request_id,
            generation,
            window_id,
            truncated,
            elapsed_ms,
            elements,
        } => {
            let payload = Arc::new(AxTreePayload {
                generation,
                window_id,
                truncated,
                elapsed_ms,
                elements,
            });
            st.last_ax_tree = Some(Arc::clone(&payload));
            if let Some(tx) = st.ax_tree_waiters.remove(&request_id) {
                let _ = tx.send(AxTreeReply::Tree(payload));
            }
        }
        ControlMessage::AxActionResponse {
            request_id,
            ok,
            error_code,
            message,
            retryable,
        } => {
            if let Some(tx) = st.ax_action_waiters.remove(&request_id) {
                let _ = tx.send(AxActionReply::Result {
                    ok,
                    error_code,
                    message,
                    retryable,
                });
            }
        }
        ControlMessage::AgentError {
            request_id,
            code,
            message,
            retryable,
        } => {
            if code.eq_ignore_ascii_case("EMERGENCY_STOP") {
                st.disconnected_reason = Some(format!("EMERGENCY_STOP: {message}"));
                for (_, tx) in st.snapshot_waiters.drain() {
                    let _ = tx.send(SnapshotReply::Error {
                        code: code.clone(),
                        message: message.clone(),
                        retryable: false,
                    });
                }
                for (_, tx) in st.ax_tree_waiters.drain() {
                    let _ = tx.send(AxTreeReply::Error {
                        code: code.clone(),
                        message: message.clone(),
                        retryable: false,
                    });
                }
                for (_, tx) in st.ax_action_waiters.drain() {
                    let _ = tx.send(AxActionReply::Error {
                        code: code.clone(),
                        message: message.clone(),
                        retryable: false,
                    });
                }
                for (_, tx) in st.window_locations_waiters.drain() {
                    let _ = tx.send(Err(Box::new(ApiResponse::err(
                        code.clone(),
                        message.clone(),
                        false,
                    ))));
                }
            } else if request_id != 0 {
                if let Some(tx) = st.snapshot_waiters.remove(&request_id) {
                    let _ = tx.send(SnapshotReply::Error {
                        code: code.clone(),
                        message: message.clone(),
                        retryable,
                    });
                }
                if let Some(tx) = st.ax_tree_waiters.remove(&request_id) {
                    let _ = tx.send(AxTreeReply::Error {
                        code: code.clone(),
                        message: message.clone(),
                        retryable,
                    });
                }
                if let Some(tx) = st.ax_action_waiters.remove(&request_id) {
                    let _ = tx.send(AxActionReply::Error {
                        code: code.clone(),
                        message: message.clone(),
                        retryable,
                    });
                }
                if let Some(tx) = st.window_locations_waiters.remove(&request_id) {
                    let _ = tx.send(Err(Box::new(ApiResponse::err(
                        code.clone(),
                        message.clone(),
                        retryable,
                    ))));
                }
            }
            st.last_unsolicited_error = Some(AgentErrorState {
                code,
                message,
                retryable,
                at: Instant::now(),
            });
        }
        ControlMessage::Disconnect => {
            st.disconnected_reason = Some("remote host closed session".into());
        }
        _ => {}
    }
}

fn format_tree_with_norm1000(tree: &AxTreePayload) -> Value {
    let nodes: Vec<Value> = tree
        .elements
        .iter()
        .map(|n| {
            let rect_1000 = rect_norm_to_norm1000(n.rect_norm);
            let cx = (n.rect_norm[0] + n.rect_norm[2] * 0.5).clamp(0.0, 1.0);
            let cy = (n.rect_norm[1] + n.rect_norm[3] * 0.5).clamp(0.0, 1.0);
            let (cx1000, cy1000) = wire_norm_to_norm1000(cx, cy);
            json!({
                "token": n.token,
                "role": n.role,
                "subrole": n.subrole,
                "name": n.name,
                "value": if n.is_secure { "" } else { &n.value },
                "rect_norm": n.rect_norm,
                "rect_1000": rect_1000,
                "center_1000": [cx1000, cy1000],
                "actions": if n.is_secure { Vec::<String>::new() } else { n.actions.clone() },
                "enabled": n.enabled,
                "focused": n.focused,
                "is_secure": n.is_secure,
            })
        })
        .collect();
    json!({
        "generation": tree.generation,
        "window_id": tree.window_id,
        "truncated": tree.truncated,
        "elapsed_ms": tree.elapsed_ms,
        "count": nodes.len(),
        "elements": nodes,
    })
}

fn resolve_socket_addrs(host: &SavedCliHost) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for raw in host.candidate_socket_strings() {
        if let Ok(addr) = raw.parse::<SocketAddr>() {
            if !out.contains(&addr) {
                out.push(addr);
            }
        } else if let Ok(iter) = raw.to_socket_addrs() {
            for addr in iter {
                if !out.contains(&addr) {
                    out.push(addr);
                }
            }
        }
    }
    out
}

fn parse_mouse_button(raw: &str) -> Result<MouseButton, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "left" | "l" => Ok(MouseButton::Left),
        "right" | "r" => Ok(MouseButton::Right),
        "middle" | "m" => Ok(MouseButton::Middle),
        other => Err(format!(
            "unknown mouse button '{other}' (expected left|right|middle)"
        )),
    }
}

fn ms_since(t0: Instant) -> f64 {
    (t0.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0
}

fn sha256_short(s: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(s.as_bytes());
    let d = hasher.finalize();
    let mut out = String::with_capacity(16);
    for b in &d[..8] {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn compute_file_sha256(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut f = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ax_tree_response_shares_arc_without_deep_clone() {
        let state = Arc::new(Mutex::new(SharedState::default()));
        let (tx, mut rx) = oneshot::channel();
        state.lock().unwrap().ax_tree_waiters.insert(7, tx);

        let elem = AxElementNode {
            token: "ax_btn_1".to_string(),
            role: "AXButton".to_string(),
            subrole: String::new(),
            name: "Save".to_string(),
            value: String::new(),
            rect_norm: [0.1, 0.2, 0.3, 0.1],
            actions: vec!["AXPress".to_string()],
            enabled: true,
            focused: false,
            is_secure: false,
        };
        handle_host_control(
            &state,
            ControlMessage::AxTreeResponse {
                request_id: 7,
                generation: 42,
                window_id: Some(100),
                truncated: false,
                elapsed_ms: 9,
                elements: vec![elem],
            },
        );

        let Ok(AxTreeReply::Tree(reply_arc)) = rx.try_recv() else {
            panic!("expected AxTreeReply::Tree");
        };
        let cached_arc = state
            .lock()
            .unwrap()
            .last_ax_tree
            .clone()
            .expect("last_ax_tree cached");
        assert!(
            Arc::ptr_eq(&reply_arc, &cached_arc),
            "last_ax_tree and waiter reply must share the exact same Arc<AxTreePayload>"
        );
        assert_eq!(cached_arc.generation, 42);
        assert_eq!(cached_arc.elements.len(), 1);
        assert_eq!(cached_arc.elements[0].token, "ax_btn_1");
    }

    #[test]
    fn prune_shot_dir_caps_retained_shots_and_preserves_unrelated_files() {
        let dir = std::env::temp_dir().join(format!(
            "vela-cli-shots-prune-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Unrelated file must never be removed.
        let keep_note = dir.join("user_notes.png");
        fs::write(&keep_note, b"keep-me").unwrap();

        // Write 20 lexicographically ordered shot files with identical/monotonic mtime.
        for i in 1..=20u32 {
            let p = dir.join(format!("vela_shot_{i:06}_{i}.png"));
            fs::write(&p, format!("shot-{i}")).unwrap();
        }

        let removed = prune_shot_dir(&dir, 16);
        assert_eq!(removed, 4);
        assert!(keep_note.exists(), "unrelated files must remain untouched");
        for i in 1..=4u32 {
            assert!(!dir.join(format!("vela_shot_{i:06}_{i}.png")).exists());
        }
        for i in 5..=20u32 {
            assert!(dir.join(format!("vela_shot_{i:06}_{i}.png")).exists());
        }

        // Idempotent when already <= max_files.
        assert_eq!(prune_shot_dir(&dir, 16), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_tree_with_norm1000_and_mouse_button_parser_behave_cleanly() {
        let tree = AxTreePayload {
            generation: 3,
            window_id: Some(9),
            truncated: true,
            elapsed_ms: 12,
            elements: vec![AxElementNode {
                token: "t1".into(),
                role: "AXTextField".into(),
                subrole: String::new(),
                name: "Search".into(),
                value: "hello".into(),
                rect_norm: [0.25, 0.5, 0.5, 0.1],
                actions: vec!["AXPress".into()],
                enabled: true,
                focused: true,
                is_secure: false,
            }],
        };
        let formatted = format_tree_with_norm1000(&tree);
        assert_eq!(formatted["generation"], 3);
        assert_eq!(formatted["truncated"], true);
        assert_eq!(formatted["elements"][0]["token"], "t1");
        assert_eq!(formatted["elements"][0]["center_1000"][0], 500);
        assert_eq!(formatted["elements"][0]["center_1000"][1], 550);

        assert_eq!(parse_mouse_button("left").unwrap(), MouseButton::Left);
        assert_eq!(parse_mouse_button("R").unwrap(), MouseButton::Right);
        assert_eq!(parse_mouse_button("middle").unwrap(), MouseButton::Middle);
        assert!(parse_mouse_button("unknown").is_err());
    }

    #[test]
    fn only_auth_errors_stop_dial_or_handshake_retries() {
        for fallback in ["CONNECT_FAILED", "HANDSHAKE_FAILED"] {
            let timeout = "all candidate endpoints failed: 127.0.0.1:54010: TLS error: QUIC handshake timed out";
            let error = connection_failure(timeout.into(), fallback).error.unwrap();
            assert_eq!(error.code, fallback);
            assert!(error.retryable);
            for reason in [
                "error 401",
                "401 unauthorized",
                "closed by peer: revoked (code 401)",
            ] {
                let error = connection_failure(reason.into(), fallback).error.unwrap();
                assert_eq!(error.code, "PAIRING_REJECTED");
                assert!(!error.retryable);
            }
        }
    }
}
