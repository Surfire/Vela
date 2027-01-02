//! QUIC Stream-per-Frame transport with:
//! - QUIC RFC 9000 1200B minimum UDP payload floor with PMTUD disabled (prevents probing >1200B over 1280B IPv6/VPN paths)
//! - TLS 1.3 certificate SHA-256 fingerprint pinning (with TOFU first-pair support)
//! - Happy Eyeballs concurrent LAN / Tailscale / pure-Rust `iroh` P2P endpoint racing
//! - GOP-epoch fenced Stream-per-Frame video sender/receiver (zero broken reference chains)
//! - RTT-gradient adaptive bitrate controller (ABR)

pub mod abr;
mod congestion;
mod datagram_media;
mod dial;
mod framing;
pub mod p2p;
pub mod playout_pacer;
mod quic_types;
pub mod rate_control;
pub mod rtc;
mod server;
mod session_tasks;
pub mod tls;
mod unlock;
pub mod usb_bridge;
mod video_order;
pub mod vision;

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::{Mutex, Notify, mpsc};
use vela_protocol::{
    AUDIO_DGRAM_FLAG_FRAME_10MS, AssetFrameHeader, AudioCodec, AudioDatagram, AudioFrameDatagram,
    AudioFrameHeader, BIDI_STREAM_FILE_TRANSFER, ControlMessage, CursorPositionDatagram,
    CursorUpdateHeader, DatagramKind, FastInputDatagram, FastInputOp, FastInputPacket,
    FileStreamHeader, GAMEPAD_FLAG_GEN_MASK, GAMEPAD_FLAG_RELIABLE_EDGE, GAMEPAD_FLAG_SLOT_MASK,
    GAMEPAD_MAX_SLOTS, GamepadState, InputAckDatagram, InputAckRumble, InputBundleEdge,
    InputBundleGamepadState, InputBundlePointerState, InputEdgePayload, InputEvent,
    MEDIA_CAP_AUDIO_DATAGRAM_V1, MEDIA_CAP_INPUT_BUNDLE_V1, POINTER_DELTA_FLAG_CUMULATIVE,
    PROTOCOL_EXTENSION_VERSION_V3, PROTOCOL_EXTENSION_VERSION_V4, PROTOCOL_EXTENSION_VERSION_V5,
    PointerDeltaCumTracker, RTC_CAPS_FLAG_PROBE_PAD, RTC_CAPS_FLAG_RX_COUNTERS, RTC_FEC_RS_GF256,
    RTC_FEC_XOR, RTC_MAX_DATAGRAM_BYTES, RTC_PROTOCOL_VERSION, RtcCapabilitiesHeader,
    StillFrameHeader, UniStreamKind, VideoFrameHeader, decode_gamepad_gen, encode_control,
    encode_gamepad_gen, unpack_gamepad_triggers,
};

pub use abr::{
    ABR_DEFAULT_MAX_FPS, ABR_DEFAULT_MAX_KBPS, AbrAction, AbrController, TransportStatsSample,
};
pub use dial::{
    UsbTransportPriority, connect_direct_with_identity, connect_race, connect_race_with_handoff,
    connect_race_with_options, connect_race_with_p2p, connect_race_with_p2p_and_usb,
};
pub use framing::{
    DISPOSABLE_FRAME_STALL_MAX_MS, DISPOSABLE_FRAME_STALL_MS, FILE_PROGRESS_MIN_BYTES,
    FILE_PROGRESS_MIN_INTERVAL, FILE_STREAM_ACK_OK, FILE_STREAM_CHUNK_BYTES,
    IDR_FRAME_STALL_MAX_MS, IDR_FRAME_STALL_MIN_MS, MAX_AUDIO_FRAME_BYTES, MAX_BINARY_ASSET_BYTES,
    MAX_CONCURRENT_PREAUTH_HANDSHAKES, MAX_CURSOR_IMAGE_BYTES, MAX_INCOMING_FILE_BYTES,
    MAX_MEDIA_FRAME_BYTES, MAX_PREAUTH_HELLO_BYTES, MAX_VIDEO_REORDER_FRAMES,
    REF_FRAME_STALL_MAX_MS, REF_FRAME_STALL_MS, RTC_VIDEO_REORDER_TIMEOUT_MAX,
    RTC_VIDEO_REORDER_TIMEOUT_MIN, VIDEO_OPEN_UNI_TIMEOUT, VIDEO_REORDER_TIMEOUT,
    VIDEO_REORDER_TIMEOUT_MAX, VIDEO_REORDER_TIMEOUT_MIN, compute_disposable_frame_stall_budget_ms,
    compute_idr_stall_budget_ms, compute_ref_frame_stall_budget_ms,
    compute_rtc_video_reorder_timeout, compute_video_reorder_timeout,
};
pub use p2p::VELA_P2P_ALPN;
pub use playout_pacer::{
    AUDIO_ADAPTIVE_MAX_TARGET_MS, AUDIO_ADAPTIVE_MIN_TARGET_MS, AdaptiveAudioJitterTracker,
    AdaptivePlayoutPacer, PLAYOUT_IDLE_RESET_GAP_NS, PLAYOUT_JITTER_ACTIVATION_NS,
    PLAYOUT_JITTER_HALF_LIFE_NS, PLAYOUT_MAX_CADENCE_FPS, PLAYOUT_MAX_DELAY_NS,
    PLAYOUT_MAX_LATE_ANCHOR_NUDGE_NS, PLAYOUT_MAX_SCHEDULE_AHEAD_NS, PLAYOUT_MIN_CADENCE_FPS,
    PLAYOUT_ULL_MAX_DELAY_NS, PLAYOUT_ULL_MAX_SCHEDULE_AHEAD_NS,
    compute_adaptive_audio_soft_catchup_extra_ms, compute_adaptive_audio_target_ms,
};
pub use rate_control::{
    BPP_DRS_DOWNSCALE_HOLD, BPP_DRS_FPS_RUNGS, BPP_DRS_SPATIAL_RUNGS, BPP_DRS_TARGET_MILLIBITS,
    BPP_DRS_UPSCALE_HOLD, BPP_DRS_UPSCALE_MIN_MILLIBITS, BppDrsAdvice, BppDrsController,
    BppDrsPriority, DIRECT_MEASURED_LAN_MAX_RTT, InitialVideoCapabilities, InitialVideoPolicy,
    PathIdentity, PathSwitchHysteresis, SAME_ENDPOINT_LAN_PROMOTE_POLLS,
    SAME_ENDPOINT_WAN_DEMOTE_MIN_RTT, SAME_ENDPOINT_WAN_DEMOTE_POLLS, STARTUP_AUDIO_RESERVE_KBPS,
    STARTUP_GOOD_WAN_MAX_RTT, STARTUP_HIGH_RTT_THRESHOLD, STARTUP_LAN_KBPS,
    STARTUP_RELAY_OR_UNKNOWN_KBPS, STARTUP_USB_KBPS, STARTUP_WAN_DEFAULT_KBPS,
    STARTUP_WAN_GOOD_KBPS, TransportPathKind, UnifiedRateController, initial_video_policy,
};
pub use server::{IncomingClient, VelaServer};
pub use tls::{
    AuthorizedClientRecord, AuthorizedClientsStore, ClientIdentity, ClientPermissionTier,
    HostAuthManager, HostIdentity, clear_client_session_cache, clear_client_session_cache_for_host,
    client_identity_dir, default_client_identity, format_fingerprint_hex, parse_fingerprint_hex,
    set_client_identity_dir, sha256_fingerprint,
};
pub use usb_bridge::{
    DEFAULT_USB_BRIDGE_PORT, MAX_USB_BRIDGE_PACKET_BYTES, UsbBridgeClient, UsbBridgePeerTracker,
    UsbBridgeServer,
};
pub use video_order::{
    ReceivedMedia, STREAM_BURST_AUDIO_CHUNK_BYTES, STREAM_BURST_IDLE_CHUNK_BYTES,
    STREAM_BURST_MAX_IDR_PACING_KBPS, STREAM_BURST_MAX_IDR_SPREAD,
    STREAM_BURST_MAX_PFRAME_PACING_KBPS, STREAM_BURST_MAX_PFRAME_SPREAD_RATIO,
    STREAM_BURST_MIN_PACING_KBPS, StreamBurstPacerPlan, compute_stream_burst_pacer_plan,
};
pub use vision::{
    VISION_LUMA_GRID_DIM, VISION_LUMA_GRID_LEN, VISION_REFINE_PASS1_DELAY_NS,
    VISION_REFINE_PASS1_MAX_QP, VISION_REFINE_PASS2_DELAY_NS, VISION_REFINE_PASS2_MAX_QP,
    VisionDirective, VisionEngine, VisionRefinePass, VisionSceneClass,
    estimate_luma_change_and_pan,
};

// Internal re-exports preserved for sibling modules (`p2p.rs`, `rtc/mod.rs`).
#[allow(unused_imports)]
pub(crate) use congestion::{
    DIRECT_QUIC_INITIAL_WINDOW_BYTES, DIRECT_QUIC_MIN_WINDOW_BYTES, DelayBoundState,
    QUIC_DATAGRAM_BUFFER_BYTES, QUIC_INITIAL_RTT, QUIC_RECEIVE_WINDOW_BYTES,
    QUIC_SEND_WINDOW_BYTES, QUIC_STREAM_RECEIVE_WINDOW_BYTES, RtcCwndFloorSrttTracker,
    compute_gated_rtc_cwnd_floor_bytes,
};
use datagram_media::{
    AudioFreshReceiver, AudioRedSenderState, FastInputRxState, GamepadRxGenState,
    InputBundleRxState, InputBundleTxState, LastGamepadWireState, audio_fresh_channel,
};
use framing::{
    ControlFrameReader, TEMP_FILE_SEQ, ensure_safe_dest_dir, format_read_exact_error,
    is_symlink_or_reparse_point,
};
use quic_types::{QuicConn, QuicRecvStream, QuicSendStream};
use video_order::{InFlightStream, ResetOnDropStream, SendVideoState, VideoReorderBuffer};

/// Decoder hints are optional. Keep two Android continuity windows even if never drained.
const MAX_SKIPPED_DISPOSABLE_IDS: usize = 128;
/// Recent host audio activity window (1.5s) keeping `StreamPerFrame` micro-burst chunks <= 16 KiB.
const STREAM_BURST_AUDIO_ACTIVE_WINDOW_MS: u64 = 1_500;

/// Authorization hook invoked inside `accept_file_stream` with `(transfer_id, size_bytes)`
/// BEFORE any temporary file is created on disk.
pub type FileTransferAuthorizer = Arc<dyn Fn(u64, u64) -> bool + Send + Sync>;

/// Keep cleanup with the open file, including while a blocking task owns it.
/// Field order closes the handle before deleting an abandoned part on Windows.
struct IncomingPart {
    file: std::fs::File,
    path: StagedPath,
}

struct StagedPath(PathBuf);

impl Drop for StagedPath {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("TLS error: {0}")]
    Tls(String),
    #[error("unauthorized peer: {0}")]
    Unauthorized(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("QUIC connect error: {0}")]
    Connect(#[from] quinn::ConnectError),
    #[error("QUIC connection error: {0}")]
    Connection(#[from] quinn::ConnectionError),
    #[error("QUIC write error: {0}")]
    Write(#[from] quinn::WriteError),
    #[error("QUIC read error: {}", format_read_exact_error(.0))]
    Read(#[from] quinn::ReadExactError),
    #[error("protocol error: {0}")]
    Protocol(#[from] vela_protocol::ProtocolError),
    #[error("file transfer error: {0}")]
    FileTransfer(String),
    #[error("P2P transport error: {0}")]
    P2p(String),
    #[error("all candidate endpoints failed: {0}")]
    AllEndpointsFailed(String),
    #[error("unlock probe timeout")]
    UnlockProbeTimeout,
    #[error("connection closed")]
    Closed,
    #[error("closed by peer: {0} (code 0)")]
    PeerShutdown(String),
}

/// Classifies authentication failures after a dial race or control read has
/// flattened transport errors to text. Addresses and peer IDs may contain 401.
pub fn is_auth_rejection(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    lower
        .split_ascii_whitespace()
        .any(|word| word.trim_matches(['(', ')', ':', ',', ';']) == "401")
        || [
            "unauthorized",
            "unauthenticated",
            "fingerprint mismatch",
            "invalid peer certificate",
            "pairing_token",
            "pairing token",
            "client_upgrade_required",
            "auth_timeout",
            "auth_read_failed",
            "peer_id_mismatch",
        ]
        .iter()
        .any(|term| lower.contains(term))
}

struct MediaReceivers {
    audio_rx: AudioFreshReceiver,
    video_rx: mpsc::Receiver<(VideoFrameHeader, Bytes)>,
    still_rx: mpsc::Receiver<(StillFrameHeader, Bytes)>,
    disposable_skip_rx: mpsc::Receiver<(u32, u32)>,
    audio_open: bool,
    video_open: bool,
    still_open: bool,
    disposable_skip_open: bool,
}

/// Point-in-time QUIC transport telemetry snapshot for ABR, CWND headroom enforcement, and
/// app-limited send-rate guards.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConnectionStatsSnapshot {
    pub lost_packets: u64,
    pub sent_packets: u64,
    pub congestion_events: u64,
    pub cwnd_bytes: u64,
    pub sent_bytes: u64,
}

/// Linearizable, lock-order-safe `watch` publisher for authoritative `AbrAction` updates.
///
/// Callers reserve a monotonic sequence while holding `rtc_sender` and publish *after*
/// releasing `rtc_sender`, preventing ABBA deadlocks against `watch::Receiver::borrow()`
/// while ensuring out-of-order releases never overwrite a newer action with a stale one.
pub(crate) struct AbrActionWatch {
    tx: tokio::sync::watch::Sender<AbrAction>,
    next_seq: AtomicU64,
    published_seq: AtomicU64,
}

impl AbrActionWatch {
    pub(crate) fn new(initial: AbrAction) -> Self {
        let (tx, _rx) = tokio::sync::watch::channel(initial);
        Self {
            tx,
            next_seq: AtomicU64::new(0),
            published_seq: AtomicU64::new(0),
        }
    }

    #[inline]
    pub(crate) fn reserve_seq(&self) -> u64 {
        self.next_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub(crate) fn publish(&self, seq: u64, action: AbrAction) {
        self.tx.send_if_modified(|cur| {
            if seq < self.published_seq.load(Ordering::Acquire) {
                return false;
            }
            self.published_seq.store(seq, Ordering::Release);
            if *cur != action {
                *cur = action;
                true
            } else {
                false
            }
        });
    }

    pub(crate) fn subscribe(&self) -> tokio::sync::watch::Receiver<AbrAction> {
        self.tx.subscribe()
    }
}

pub struct VelaSession {
    pub(crate) conn: QuicConn,
    peer_auth_id: Option<String>,
    prefetched_control: Mutex<Option<ControlMessage>>,
    pub(crate) ctrl_send: Mutex<QuicSendStream>,
    ctrl_recv: Mutex<ControlFrameReader>,
    injected_control_rx: Mutex<mpsc::Receiver<ControlMessage>>,
    unlock_watch: Arc<std::sync::Mutex<unlock::UnlockWatch>>,
    peer_ext_version: Arc<AtomicU16>,
    peer_media_flags: Arc<AtomicU32>,
    fast_input_send: Mutex<Option<QuicSendStream>>,
    cursor_send: Mutex<Option<QuicSendStream>>,
    pub(crate) fast_input_dgram_seq: std::sync::Mutex<u32>,
    cursor_dgram_seq: std::sync::Mutex<u32>,
    last_audio_dgram_opus: std::sync::Mutex<Option<(u32, Bytes)>>,
    pointer_delta_dgram_sent: AtomicU32,
    pointer_delta_stream_sent: AtomicU32,
    last_stylus_flags: std::sync::Mutex<Option<u8>>,
    last_gamepad_state:
        std::sync::Mutex<[Option<LastGamepadWireState>; GAMEPAD_MAX_SLOTS as usize]>,
    #[allow(clippy::type_complexity)]
    last_cursor_state: std::sync::Mutex<Option<(bool, bool, u64, u32, u32)>>,
    audio_red_tx: std::sync::Mutex<AudioRedSenderState>,
    client_audio_red_tx: std::sync::Mutex<AudioRedSenderState>,
    input_bundle_tx: Arc<std::sync::Mutex<InputBundleTxState>>,
    input_bundle_rx: Arc<std::sync::Mutex<InputBundleRxState>>,
    input_bundle_rtx_notify: Arc<Notify>,
    congestion_tracker: std::sync::Mutex<p2p::MonotonicCongestionAccumulator>,
    send_video_state: Mutex<SendVideoState>,
    recv_video_order: Mutex<VideoReorderBuffer>,
    skipped_disposable_ids: std::sync::Mutex<VecDeque<(u32, u32)>>,
    latest_video_gop: Arc<AtomicU32>,
    media_rx: Mutex<MediaReceivers>,
    fast_input_rx: Mutex<FastInputRxState>,
    cursor_rx: Mutex<mpsc::Receiver<(CursorUpdateHeader, Bytes)>>,
    asset_rx: Mutex<mpsc::Receiver<(AssetFrameHeader, Bytes)>>,
    client_audio_rx: Mutex<AudioFreshReceiver>,
    rtc_caps_rx: Mutex<mpsc::Receiver<RtcCapabilitiesHeader>>,
    file_authorizer: std::sync::Mutex<Option<FileTransferAuthorizer>>,
    rtc_peer_capable: Arc<AtomicBool>,
    rtc_sender: Arc<std::sync::Mutex<rtc::RtcSenderEngine>>,
    rtc_send_serial: Mutex<()>,
    rtc_fec_offload_sem: Arc<tokio::sync::Semaphore>,
    rtc_active_mode: Arc<AtomicBool>,
    rtc_pacer_rate_bps: Arc<AtomicU64>,
    rtc_receiver: Arc<std::sync::Mutex<rtc::RtcReceiverEngine>>,
    rtc_pacer_notify: Arc<Notify>,
    rtc_pacer_queue_delay_ms: Arc<AtomicU32>,
    rtc_cwnd_floor: Arc<AtomicU64>,
    rtc_cwnd_srtt_tracker: Arc<std::sync::Mutex<RtcCwndFloorSrttTracker>>,
    session_started_at: Instant,
    last_audio_tx_elapsed_ms: AtomicU64,
    audio_bitrate_kbps_cached: AtomicU32,
    stream_pacing_target_kbps: AtomicU32,
    stream_pacing_target_fps: AtomicU8,
    rtc_last_shard_elapsed_ms: Arc<AtomicU64>,
    rtc_estimated_jitter_us: Arc<AtomicU64>,
    rtc_quic_loss_state: std::sync::Mutex<(u64, u64, f64, Instant)>,
    path_epoch: Arc<AtomicU64>,
    abr_action_watch: Arc<AbrActionWatch>,
    last_path_identity: std::sync::Mutex<(PathIdentity, PathSwitchHysteresis)>,
    pending_stream_roam_idr: Arc<AtomicBool>,
    demux_task: tokio::task::AbortHandle,
    dgram_task: tokio::task::AbortHandle,
    rtc_rx_task: tokio::task::AbortHandle,
    rtc_pacer_task: tokio::task::AbortHandle,
    rtc_feedback_task: tokio::task::AbortHandle,
    input_bundle_rtx_task: tokio::task::AbortHandle,
    usb_eof_task: Option<tokio::task::AbortHandle>,
    _usb_bridge: Option<UsbBridgeClient>,
    pub(crate) server_usb_bridge_peers: Option<UsbBridgePeerTracker>,
    pub(crate) zero_rtt_resumed: bool,
}

impl Drop for VelaSession {
    fn drop(&mut self) {
        self.rtc_cwnd_floor.store(0, Ordering::Relaxed);
        self.demux_task.abort();
        self.dgram_task.abort();
        self.rtc_rx_task.abort();
        self.rtc_pacer_task.abort();
        self.rtc_feedback_task.abort();
        self.input_bundle_rtx_task.abort();
        if let Some(h) = self.usb_eof_task.take() {
            h.abort();
        }
        self.close();
    }
}

impl VelaSession {
    pub(crate) fn new(
        conn: QuicConn,
        ctrl_send: QuicSendStream,
        ctrl_recv: QuicRecvStream,
        prefetched_control: Option<ControlMessage>,
        peer_auth_id: Option<String>,
        rtc_cwnd_floor: Arc<AtomicU64>,
    ) -> Self {
        // Keep Stream 0 control (clicks, key events, Ping/Pong) strictly above video & file transfer
        // and just below real-time audio (`i32::MAX`).
        ctrl_send.set_priority(i32::MAX - 1);
        let (audio_tx, audio_rx) = audio_fresh_channel();
        let (video_tx, video_rx) = mpsc::channel(64);
        let (still_tx, still_rx) = mpsc::channel(8);
        let (disposable_skip_tx, disposable_skip_rx) = mpsc::channel(64);
        let (fast_input_tx, fast_input_rx) = mpsc::channel::<(FastInputPacket, bool)>(256);
        let (injected_control_tx, injected_control_rx) = mpsc::channel::<ControlMessage>(256);
        let (cursor_tx, cursor_rx) = mpsc::channel(64);
        let (asset_tx, asset_rx) = mpsc::channel(16);
        let (client_audio_tx, client_audio_rx) = audio_fresh_channel();
        let (rtc_caps_tx, rtc_caps_rx) = mpsc::channel(8);
        let peer_media_flags = Arc::new(AtomicU32::new(0));
        let input_bundle_tx = Arc::new(std::sync::Mutex::new(InputBundleTxState::default()));
        let input_bundle_rx = Arc::new(std::sync::Mutex::new(InputBundleRxState::default()));
        let input_bundle_rtx_notify = Arc::new(Notify::new());
        let latest_video_gop = Arc::new(AtomicU32::new(0));
        let rtc_peer_capable = Arc::new(AtomicBool::new(false));
        let pending_stream_roam_idr = Arc::new(AtomicBool::new(false));
        let rtc_epoch = Instant::now();
        let initial_path_identity = conn.path_identity(false, None);
        let path_epoch = Arc::new(AtomicU64::new(0));
        let rtc_sender = Arc::new(std::sync::Mutex::new(rtc::RtcSenderEngine::new(
            20_000,
            ABR_DEFAULT_MAX_KBPS,
            ABR_DEFAULT_MAX_FPS,
            rtc::RtcRoutingPolicy::AutoPreferRtcOnWan,
            rtc_epoch,
        )));
        let rtc_active_mode = Arc::new(AtomicBool::new(false));
        let (initial_pacer_bps, initial_abr_action) = {
            let sender = rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            (sender.base_pacer_rate_bps(), sender.current_abr_action())
        };
        let rtc_pacer_rate_bps = Arc::new(AtomicU64::new(initial_pacer_bps));
        let abr_action_watch = Arc::new(AbrActionWatch::new(initial_abr_action));
        let rtc_receiver = Arc::new(std::sync::Mutex::new(rtc::RtcReceiverEngine::new(
            rtc_epoch,
        )));
        let rtc_pacer_notify = Arc::new(Notify::new());
        let rtc_pacer_queue_delay_ms = Arc::new(AtomicU32::new(0));
        let rtc_cwnd_srtt_tracker =
            Arc::new(std::sync::Mutex::new(RtcCwndFloorSrttTracker::default()));
        let rtc_last_shard_elapsed_ms =
            Arc::new(AtomicU64::new(session_tasks::RTC_LAST_SHARD_NONE));
        let rtc_estimated_jitter_us = Arc::new(AtomicU64::new(0));

        let task_handles = session_tasks::spawn_session_tasks(session_tasks::SessionTaskInputs {
            conn: conn.clone(),
            session_started_at: rtc_epoch,
            audio_tx,
            video_tx,
            still_tx,
            disposable_skip_tx,
            fast_input_tx,
            injected_control_tx,
            peer_media_flags: peer_media_flags.clone(),
            cursor_tx,
            asset_tx,
            client_audio_tx,
            rtc_caps_tx,
            input_bundle_tx: input_bundle_tx.clone(),
            input_bundle_rx: input_bundle_rx.clone(),
            input_bundle_rtx_notify: input_bundle_rtx_notify.clone(),
            latest_video_gop: latest_video_gop.clone(),
            rtc_peer_capable: rtc_peer_capable.clone(),
            pending_stream_roam_idr: pending_stream_roam_idr.clone(),
            rtc_sender: rtc_sender.clone(),
            rtc_active_mode: rtc_active_mode.clone(),
            rtc_pacer_rate_bps: rtc_pacer_rate_bps.clone(),
            rtc_receiver: rtc_receiver.clone(),
            rtc_pacer_notify: rtc_pacer_notify.clone(),
            rtc_pacer_queue_delay_ms: rtc_pacer_queue_delay_ms.clone(),
            rtc_cwnd_floor: rtc_cwnd_floor.clone(),
            rtc_cwnd_srtt_tracker: rtc_cwnd_srtt_tracker.clone(),
            rtc_last_shard_elapsed_ms: rtc_last_shard_elapsed_ms.clone(),
            rtc_estimated_jitter_us: rtc_estimated_jitter_us.clone(),
            path_epoch: path_epoch.clone(),
            abr_action_watch: abr_action_watch.clone(),
        });

        Self {
            conn,
            peer_auth_id,
            prefetched_control: Mutex::new(prefetched_control),
            ctrl_send: Mutex::new(ctrl_send),
            ctrl_recv: Mutex::new(ControlFrameReader::new(ctrl_recv)),
            injected_control_rx: Mutex::new(injected_control_rx),
            unlock_watch: Arc::default(),
            peer_ext_version: Arc::new(AtomicU16::new(0)),
            peer_media_flags,
            fast_input_send: Mutex::new(None),
            cursor_send: Mutex::new(None),
            fast_input_dgram_seq: std::sync::Mutex::new(1),
            cursor_dgram_seq: std::sync::Mutex::new(1),
            last_audio_dgram_opus: std::sync::Mutex::new(None),
            pointer_delta_dgram_sent: AtomicU32::new(0),
            pointer_delta_stream_sent: AtomicU32::new(0),
            last_stylus_flags: std::sync::Mutex::new(None),
            last_gamepad_state: std::sync::Mutex::new([None; GAMEPAD_MAX_SLOTS as usize]),
            last_cursor_state: std::sync::Mutex::new(None),
            audio_red_tx: std::sync::Mutex::new(AudioRedSenderState::default()),
            client_audio_red_tx: std::sync::Mutex::new(AudioRedSenderState::default()),
            input_bundle_tx,
            input_bundle_rx,
            input_bundle_rtx_notify,
            congestion_tracker: std::sync::Mutex::new(p2p::MonotonicCongestionAccumulator::new()),
            send_video_state: Mutex::new(SendVideoState::default()),
            recv_video_order: Mutex::new(VideoReorderBuffer::default()),
            skipped_disposable_ids: std::sync::Mutex::new(VecDeque::new()),
            latest_video_gop,
            media_rx: Mutex::new(MediaReceivers {
                audio_rx,
                video_rx,
                still_rx,
                disposable_skip_rx,
                audio_open: true,
                video_open: true,
                still_open: true,
                disposable_skip_open: true,
            }),
            fast_input_rx: Mutex::new(FastInputRxState {
                rx: fast_input_rx,
                gamepad_gen_state: [GamepadRxGenState::default(); GAMEPAD_MAX_SLOTS as usize],
                pointer_delta_tracker: PointerDeltaCumTracker::new(),
            }),
            cursor_rx: Mutex::new(cursor_rx),
            asset_rx: Mutex::new(asset_rx),
            client_audio_rx: Mutex::new(client_audio_rx),
            rtc_caps_rx: Mutex::new(rtc_caps_rx),
            file_authorizer: std::sync::Mutex::new(None),
            rtc_peer_capable,
            rtc_sender,
            rtc_send_serial: Mutex::new(()),
            rtc_fec_offload_sem: Arc::new(tokio::sync::Semaphore::new(1)),
            rtc_active_mode,
            rtc_pacer_rate_bps,
            rtc_receiver,
            rtc_pacer_notify,
            rtc_pacer_queue_delay_ms,
            rtc_cwnd_floor,
            rtc_cwnd_srtt_tracker,
            session_started_at: rtc_epoch,
            last_audio_tx_elapsed_ms: AtomicU64::new(0),
            audio_bitrate_kbps_cached: AtomicU32::new(0),
            stream_pacing_target_kbps: AtomicU32::new(ABR_DEFAULT_MAX_KBPS),
            stream_pacing_target_fps: AtomicU8::new(ABR_DEFAULT_MAX_FPS),
            rtc_last_shard_elapsed_ms,
            rtc_estimated_jitter_us,
            rtc_quic_loss_state: std::sync::Mutex::new((0, 0, 0.0, Instant::now())),
            path_epoch,
            abr_action_watch,
            last_path_identity: std::sync::Mutex::new((
                initial_path_identity,
                PathSwitchHysteresis::default(),
            )),
            pending_stream_roam_idr,
            demux_task: task_handles.demux_task,
            dgram_task: task_handles.dgram_task,
            rtc_rx_task: task_handles.rtc_rx_task,
            rtc_pacer_task: task_handles.rtc_pacer_task,
            rtc_feedback_task: task_handles.rtc_feedback_task,
            input_bundle_rtx_task: task_handles.input_bundle_rtx_task,
            usb_eof_task: None,
            _usb_bridge: None,
            server_usb_bridge_peers: None,
            zero_rtt_resumed: false,
        }
    }

    pub(crate) fn attach_usb_bridge(&mut self, bridge: UsbBridgeClient) {
        let conn = self.conn.clone();
        let mut eof_fut = Box::pin(bridge.eof_notify().notified_owned());
        eof_fut.as_mut().enable();
        // Quinn's explicit close overwrites a previously received ApplicationClosed
        // with LocallyClosed. Keep the peer reason when EOF follows a graceful exit.
        let close_if_open = move || {
            if !conn.is_closed() {
                conn.close_with_code(0, b"usb_bridge_eof");
            }
        };
        if bridge.is_eof() {
            close_if_open();
        } else {
            let watcher = tokio::spawn(async move {
                eof_fut.await;
                close_if_open();
            });
            self.usb_eof_task = Some(watcher.abort_handle());
        }
        self._usb_bridge = Some(bridge);
    }

    pub fn rtt(&self) -> Duration {
        self.conn.rtt()
    }

    /// Returns the live QUIC smoothed RTT in milliseconds (clamped to `u32::MAX`).
    pub fn live_rtt_ms(&self) -> u32 {
        self.conn.rtt().as_millis().min(u32::MAX as u128) as u32
    }

    /// Returns `true` if this direct QUIC session resumed via TLS 1.3 0-RTT early data against a
    /// pinned host fingerprint.
    pub fn is_zero_rtt_resumed(&self) -> bool {
        self.zero_rtt_resumed
    }

    /// Stores negotiated peer `MediaCapabilitiesV2.media_flags` bitmask (`0x01` Audio RED,
    /// `0x02` InputBundle/InputAck, `0x04` BinaryAsset offload).
    pub fn set_peer_media_flags(&self, flags: u32) {
        self.peer_media_flags.store(flags, Ordering::Release);
    }

    /// Returns the currently negotiated peer `MediaCapabilitiesV2.media_flags` bitmask.
    pub fn peer_media_flags(&self) -> u32 {
        self.peer_media_flags.load(Ordering::Acquire)
    }

    /// Returns the current congestion-gated `rtc_cwnd_floor` atomic value (bytes).
    pub fn rtc_cwnd_floor_bytes(&self) -> u64 {
        self.rtc_cwnd_floor.load(Ordering::Relaxed)
    }

    /// Returns strictly monotonic cumulative `(lost_packets, sent_packets, congestion_events)`
    /// from QUIC stats (preserving congestion continuity across `iroh` Relay <-> Direct switches).
    pub fn connection_stats_snapshot(&self) -> (u64, u64, u64) {
        let s = self.connection_abr_stats_snapshot();
        (s.lost_packets, s.sent_packets, s.congestion_events)
    }

    /// Returns live QUIC path & throughput counters (`lost_packets`, `sent_packets`,
    /// monotonic `congestion_events`, live `cwnd_bytes`, and cumulative `sent_bytes`) for ABR
    /// CWND headroom capping and app-limited guards.
    pub fn connection_abr_stats_snapshot(&self) -> ConnectionStatsSnapshot {
        let (lost, sent, path_addr, raw_congestion, cwnd_bytes, sent_bytes) =
            self.conn.abr_stats_snapshot_with_path();
        let monotonic_congestion = self
            .congestion_tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .observe_path(path_addr, raw_congestion);
        ConnectionStatsSnapshot {
            lost_packets: lost,
            sent_packets: sent,
            congestion_events: monotonic_congestion,
            cwnd_bytes,
            sent_bytes,
        }
    }

    /// Returns the cryptographically verified peer identity (`"tls:<64hex>"` or `"p2p:<id>"`).
    pub fn peer_auth_id(&self) -> Option<&str> {
        self.peer_auth_id.as_deref()
    }

    pub fn remote_address(&self) -> SocketAddr {
        self.conn.remote_address()
    }

    /// Live peer endpoint label: `"ip:port"` for direct QUIC, or dynamically refreshed
    /// `"p2p:direct:<short_id>"` / `"p2p:relay:<short_id>"` for `iroh` P2P.
    pub fn remote_label(&self) -> String {
        self.conn.remote_label()
    }

    /// Live check for whether an `iroh` P2P connection has upgraded from relay to direct UDP.
    pub fn is_p2p_direct(&self) -> bool {
        self.conn.is_p2p_direct()
    }

    /// Returns `true` iff this server-side session arrived through an active `UsbBridgeServer`
    /// tunnel (and its current peer address is still registered on that live bridge).
    /// Direct loopback UDP connections bypassing `UsbBridgeServer` strictly return `false`.
    pub fn is_via_usb_bridge(&self) -> bool {
        if self._usb_bridge.is_some() {
            return self._usb_bridge.as_ref().is_some_and(|b| !b.is_eof());
        }
        self.server_usb_bridge_peers
            .as_ref()
            .is_some_and(|tracker| tracker.contains(self.conn.remote_address()))
    }

    /// Current monotonically increasing path epoch (bumped on every verified path switch or rebind).
    pub fn path_epoch(&self) -> u64 {
        self.path_epoch.load(Ordering::Acquire)
    }

    /// Returns the live structured [`PathIdentity`] derived strictly from transport provenance
    /// (USB bridge tracker, `iroh` selected path type, socket IP, and measured RTT).
    pub fn path_identity(&self) -> PathIdentity {
        let raw_rtt = self.conn.rtt();
        let observed_rtt = (raw_rtt != QUIC_INITIAL_RTT && !raw_rtt.is_zero()).then_some(raw_rtt);
        self.conn
            .path_identity(self.is_via_usb_bridge(), observed_rtt)
    }

    /// Computes the conservative [`InitialVideoPolicy`] for the current live path and capabilities.
    pub fn current_initial_video_policy(
        &self,
        capabilities: InitialVideoCapabilities,
    ) -> InitialVideoPolicy {
        let identity = self.path_identity();
        let raw_rtt = self.conn.rtt();
        let observed_rtt = (raw_rtt != QUIC_INITIAL_RTT && !raw_rtt.is_zero()).then_some(raw_rtt);
        initial_video_policy(identity.kind, observed_rtt, capabilities)
    }

    /// Initializes the session rate controller for cold start using the conservative policy while
    /// keeping startup ramp enabled so healthy feedback climbs promptly.
    pub fn seed_abr_cold_start(&self, kbps: u32, fps: u8) {
        let now = Instant::now();
        let identity = self.path_identity();
        *self
            .last_path_identity
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = (identity, PathSwitchHysteresis::default());
        let (pacing_bps, abr_seq, abr_action) = {
            let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            sender.seed_cold_start(kbps, fps, now);
            let abr_seq = self.abr_action_watch.reserve_seq();
            (
                sender.base_pacer_rate_bps(),
                abr_seq,
                sender.current_abr_action(),
            )
        };
        self.abr_action_watch.publish(abr_seq, abr_action);
        self.rtc_pacer_rate_bps.store(pacing_bps, Ordering::Relaxed);
        self.stream_pacing_target_kbps
            .store(kbps, Ordering::Relaxed);
        self.stream_pacing_target_fps.store(fps, Ordering::Relaxed);
    }

    /// Host-friendly path-change reset entry point that does **not** force a UDP socket rebind.
    /// Bumps `path_epoch`, resets Stream/GCC/pacer/NACK/reassembler/congestion baselines, seeds
    /// the new conservative policy, and requests a fresh GOP IDR.
    pub fn on_path_changed(
        &self,
        new_identity: PathIdentity,
        policy: InitialVideoPolicy,
    ) -> Option<u64> {
        let now = Instant::now();
        let new_epoch = self.path_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        *self
            .last_path_identity
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = (new_identity, PathSwitchHysteresis::default());
        let (reset, active_rtc, pacing_bps, abr_seq, abr_action) = {
            let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            let reset = sender.on_path_changed(
                new_epoch,
                policy.initial_bitrate_kbps,
                policy.initial_fps,
                now,
            );
            let abr_seq = self.abr_action_watch.reserve_seq();
            (
                reset,
                sender.video_transport_mode() == rtc::VideoTransportMode::VelaRtc,
                sender.base_pacer_rate_bps(),
                abr_seq,
                sender.current_abr_action(),
            )
        };
        self.abr_action_watch.publish(abr_seq, abr_action);
        self.rtc_active_mode.store(active_rtc, Ordering::Relaxed);
        self.rtc_pacer_rate_bps.store(pacing_bps, Ordering::Relaxed);
        self.stream_pacing_target_kbps
            .store(policy.initial_bitrate_kbps, Ordering::Relaxed);
        self.stream_pacing_target_fps
            .store(policy.initial_fps, Ordering::Relaxed);
        if !reset {
            return None;
        }
        self.rtc_receiver
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reset_on_roam(now);
        self.rtc_estimated_jitter_us.store(0, Ordering::Relaxed);
        let (lost, sent, _, _) = self.conn.stats_snapshot_with_path();
        *self
            .rtc_quic_loss_state
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = (lost, sent, 0.0, now);
        self.pending_stream_roam_idr.store(true, Ordering::Release);
        Some(new_epoch)
    }

    /// Checks whether the live [`PathIdentity`] switched since the last observation (with
    /// same-endpoint `LanDirect <-> WanDirect` hysteresis so transient Wi-Fi RTT jitter on the
    /// exact same IP never triggers fake roam resets) and, if so, runs [`Self::on_path_changed`].
    pub fn poll_path_change_and_reset(
        &self,
        capabilities: InitialVideoCapabilities,
    ) -> Option<(u64, PathIdentity, InitialVideoPolicy, AbrAction)> {
        let raw_rtt = self.conn.rtt();
        let observed_rtt = (raw_rtt != QUIC_INITIAL_RTT && !raw_rtt.is_zero()).then_some(raw_rtt);
        let current = self
            .conn
            .path_identity(self.is_via_usb_bridge(), observed_rtt);
        let should_switch = {
            let mut guard = self
                .last_path_identity
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let prev = guard.0;
            guard.1.evaluate(prev, current, observed_rtt)
        };
        if !should_switch {
            return None;
        }
        let policy = initial_video_policy(current.kind, observed_rtt, capabilities);
        let new_epoch = self.on_path_changed(current, policy)?;
        let action = self.current_abr_action();
        Some((new_epoch, current, policy, action))
    }

    /// Builds the local `ControlMessage::RtcMediaCapabilities` advertisement for `vela-rtc`
    /// negotiation (`version = 1`, `max_datagram_bytes = 1080`, XOR + GF(2^8) RS FEC).
    pub fn local_rtc_capabilities() -> ControlMessage {
        Self::local_rtc_capabilities_header().into_control_message()
    }

    /// Builds the local `UniStreamKind::RtcCapabilities` (`0x09`) header for backward-compatible
    /// `vela-rtc` capability advertisement that legacy v0.6/v0.7 peers safely ignore.
    pub fn local_rtc_capabilities_header() -> RtcCapabilitiesHeader {
        RtcCapabilitiesHeader {
            version: RTC_PROTOCOL_VERSION,
            max_datagram_bytes: RTC_MAX_DATAGRAM_BYTES as u16,
            fec_schemes: RTC_FEC_XOR | RTC_FEC_RS_GF256,
            adaptive_enabled: true,
            feature_flags: RTC_CAPS_FLAG_RX_COUNTERS | RTC_CAPS_FLAG_PROBE_PAD,
        }
    }

    /// Advertises `vela-rtc` media capabilities over a dedicated `UniStreamKind::RtcCapabilities`
    /// (`0x09`) uni-stream instead of Stream-0 `ControlMessage::RtcMediaCapabilities` (`59`).
    ///
    /// Legacy v0.6/v0.7 peers that do not recognize `0x09` safely reply with `STOP_SENDING(0)` on
    /// this uni-stream without tearing down Stream 0 or disconnecting the QUIC session across
    /// Direct QUIC, USB-C, and `iroh` P2P.
    pub async fn send_rtc_capabilities_stream(
        &self,
        caps: RtcCapabilitiesHeader,
    ) -> Result<(), TransportError> {
        let mut buf = BytesMut::with_capacity(1 + RtcCapabilitiesHeader::WIRE_LEN);
        caps.encode(&mut buf);
        let mut uni = self.conn.open_uni().await?;
        uni.set_priority(i32::MAX - 2);
        if let Err(err) = uni.write_all(&buf).await {
            if !self.conn.is_closed() {
                return Ok(());
            }
            return Err(err);
        }
        uni.finish();
        Ok(())
    }

    /// Receives the next peer `vela-rtc` capability advertisement delivered over
    /// `UniStreamKind::RtcCapabilities` (`0x09`).
    pub async fn recv_rtc_capabilities(&self) -> Result<RtcCapabilitiesHeader, TransportError> {
        self.rtc_caps_rx
            .lock()
            .await
            .recv()
            .await
            .ok_or(TransportError::Closed)
    }

    /// Records the remote peer's advertised `vela-rtc` media capabilities.
    /// Legacy peers that never send `RtcMediaCapabilities` remain pinned to zero-tax `StreamPerFrame`.
    pub fn set_peer_rtc_capabilities(
        &self,
        version: u16,
        max_datagram_bytes: u16,
        fec_schemes: u8,
        adaptive_enabled: bool,
    ) {
        let (active_rtc, capable, abr_seq, abr_action) = {
            let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            sender.set_peer_capabilities(
                version,
                max_datagram_bytes,
                fec_schemes,
                adaptive_enabled,
            );
            let active_rtc = sender.video_transport_mode() == rtc::VideoTransportMode::VelaRtc;
            if sender.take_pending_stream_exit_idr() {
                self.pending_stream_roam_idr.store(true, Ordering::Release);
            }
            let capable = sender.router().is_peer_rtc_capable();
            let abr_seq = self.abr_action_watch.reserve_seq();
            (active_rtc, capable, abr_seq, sender.current_abr_action())
        };
        self.rtc_receiver
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_peer_capabilities(version, fec_schemes, adaptive_enabled);
        self.rtc_active_mode.store(active_rtc, Ordering::Relaxed);
        self.rtc_peer_capable.store(capable, Ordering::Release);
        self.abr_action_watch.publish(abr_seq, abr_action);
    }

    /// Returns `true` once the remote peer has advertised compatible `vela-rtc` capabilities
    /// (via `0x09` `UniStreamKind::RtcCapabilities` or Stream-0 `RtcMediaCapabilities`).
    pub fn is_rtc_peer_capable(&self) -> bool {
        self.rtc_peer_capable.load(Ordering::Acquire)
    }

    /// Overrides the `vela-rtc` path routing policy (`Auto`, `AutoPreferRtcOnWan`, `ForceStream`,
    /// `ForceRtcIfNegotiated`).
    pub fn set_rtc_routing_policy(&self, policy: rtc::RtcRoutingPolicy) {
        let (active_rtc, abr_seq, abr_action) = {
            let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            sender.set_routing_policy(policy);
            let active_rtc = sender.video_transport_mode() == rtc::VideoTransportMode::VelaRtc;
            if sender.take_pending_stream_exit_idr() {
                self.pending_stream_roam_idr.store(true, Ordering::Release);
            }
            let abr_seq = self.abr_action_watch.reserve_seq();
            (active_rtc, abr_seq, sender.current_abr_action())
        };
        self.rtc_active_mode.store(active_rtc, Ordering::Relaxed);
        self.abr_action_watch.publish(abr_seq, abr_action);
    }

    /// Updates the unified maximum bitrate & frame-rate caps across BOTH `StreamPerFrame` and
    /// `VelaRtc` (preserving any active `ultra_low_rtt_floor_kbps` boost) and returns the
    /// effective `(max_kbps, max_fps)`.
    pub fn set_abr_caps(&self, max_kbps: u32, max_fps: u8) -> (u32, u8) {
        let (caps, abr_seq, abr_action) = {
            let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            let caps = sender.set_target_caps(max_kbps, max_fps);
            let abr_seq = self.abr_action_watch.reserve_seq();
            (caps, abr_seq, sender.current_abr_action())
        };
        self.abr_action_watch.publish(abr_seq, abr_action);
        caps
    }

    /// Sets or clears the unified ultra-low-RTT / USB-C bitrate ceiling floor (e.g. `45_000` kbps)
    /// across both `StreamPerFrame` and `VelaRtc`, returning the effective `(max_kbps, max_fps)`.
    pub fn set_abr_ultra_low_rtt_floor_kbps(&self, floor_kbps: u32) -> (u32, u8) {
        let (caps, abr_seq, abr_action) = {
            let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            let caps = sender.set_ultra_low_rtt_floor_kbps(floor_kbps);
            let abr_seq = self.abr_action_watch.reserve_seq();
            (caps, abr_seq, sender.current_abr_action())
        };
        self.abr_action_watch.publish(abr_seq, abr_action);
        caps
    }

    /// Returns the unified `(max_kbps, max_fps)` caps currently active on this session.
    pub fn abr_caps(&self) -> (u32, u8) {
        self.rtc_sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .target_caps()
    }

    /// Reports the active host audio wire bitrate in kbps (e.g. `96` for Opus, `1650` for PCM16,
    /// `0` when muted) so the unified rate controller deducts it accurately across the full video
    /// target bitrate range.
    pub fn set_audio_bitrate_kbps(&self, kbps: u32) {
        self.audio_bitrate_kbps_cached
            .store(kbps, Ordering::Relaxed);
        let (abr_seq, abr_action) = {
            let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            sender.set_audio_bitrate_kbps(kbps);
            let abr_seq = self.abr_action_watch.reserve_seq();
            (abr_seq, sender.current_abr_action())
        };
        self.abr_action_watch.publish(abr_seq, abr_action);
    }

    /// Lock-free check indicating whether host audio is currently active (either configured with
    /// non-zero bitrate or transmitted within the last 1.5s), bounding `StreamPerFrame` micro-burst
    /// video chunks to `16 KiB` so 10ms audio never queues behind large video frames.
    #[inline]
    fn is_audio_tx_recently_active(&self, now: Instant) -> bool {
        if self.audio_bitrate_kbps_cached.load(Ordering::Relaxed) > 0 {
            return true;
        }
        let last_ms = self.last_audio_tx_elapsed_ms.load(Ordering::Relaxed);
        if last_ms == 0 {
            return false;
        }
        let now_ms = now
            .saturating_duration_since(self.session_started_at)
            .as_millis() as u64;
        now_ms.saturating_sub(last_ms) <= STREAM_BURST_AUDIO_ACTIVE_WINDOW_MS
    }

    /// Returns the currently accounted audio wire bitrate in kbps.
    pub fn audio_bitrate_kbps(&self) -> u32 {
        self.rtc_sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .audio_bitrate_kbps()
    }

    /// Feeds a periodic QUIC stats sample into the unified rate controller.
    /// In `VelaRtc` mode this is a guaranteed no-op returning GCC's authoritative media action.
    /// Synthetic `ref_stalled = true` calls while a clean mode-handoff / roam IDR fence is
    /// already armed (`pending_stream_roam_idr`) also return the current action unchanged so
    /// already-queued mid-GOP P-frames never cascade false `0.70^N` ABR collapses on clean LAN.
    pub fn on_stream_abr_sample(
        &self,
        sample: TransportStatsSample,
        ref_stalled: bool,
    ) -> AbrAction {
        if ref_stalled && self.pending_stream_roam_idr.load(Ordering::Acquire) {
            return self.current_abr_action();
        }
        let (abr_seq, action) = {
            let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            let action = sender.on_stream_sample(Instant::now(), sample, ref_stalled);
            let abr_seq = self.abr_action_watch.reserve_seq();
            (abr_seq, action)
        };
        self.abr_action_watch.publish(abr_seq, action);
        self.stream_pacing_target_kbps
            .store(action.target_bitrate_kbps, Ordering::Relaxed);
        self.stream_pacing_target_fps
            .store(action.target_fps, Ordering::Relaxed);
        action
    }

    /// Epoch-guarded [`Self::on_stream_abr_sample`]: samples captured before a path switch are ignored.
    pub fn on_stream_abr_sample_for_epoch(
        &self,
        epoch: u64,
        sample: TransportStatsSample,
        ref_stalled: bool,
    ) -> AbrAction {
        if ref_stalled && self.pending_stream_roam_idr.load(Ordering::Acquire) {
            return self.current_abr_action();
        }
        let (abr_seq, action) = {
            let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            let action =
                sender.on_stream_sample_for_epoch(epoch, Instant::now(), sample, ref_stalled);
            let abr_seq = self.abr_action_watch.reserve_seq();
            (abr_seq, action)
        };
        self.abr_action_watch.publish(abr_seq, action);
        self.stream_pacing_target_kbps
            .store(action.target_bitrate_kbps, Ordering::Relaxed);
        self.stream_pacing_target_fps
            .store(action.target_fps, Ordering::Relaxed);
        action
    }

    /// Returns the single authoritative `AbrAction` for whichever transport mode is currently active.
    pub fn current_abr_action(&self) -> AbrAction {
        self.rtc_sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current_abr_action()
    }

    /// Subscribes to event-driven `AbrAction` updates delivered immediately (0ms poll lag)
    /// whenever `0x18` feedback, `StreamPerFrame` ABR ticks, mode switches, cap updates, or
    /// path/seed transitions change the authoritative target bitrate or FPS.
    pub fn subscribe_abr_action(&self) -> tokio::sync::watch::Receiver<AbrAction> {
        self.abr_action_watch.subscribe()
    }

    /// Explicitly seeds the unified rate controller and pacer to `(kbps, fps)` immediately.
    pub fn seed_abr_rate(&self, kbps: u32, fps: u8) {
        let (pacing_bps, abr_seq, abr_action) = {
            let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            sender.seed_rate(kbps, fps, Instant::now());
            let abr_seq = self.abr_action_watch.reserve_seq();
            (
                sender.base_pacer_rate_bps(),
                abr_seq,
                sender.current_abr_action(),
            )
        };
        self.abr_action_watch.publish(abr_seq, abr_action);
        self.rtc_pacer_rate_bps.store(pacing_bps, Ordering::Relaxed);
        self.stream_pacing_target_kbps
            .store(kbps, Ordering::Relaxed);
        self.stream_pacing_target_fps.store(fps, Ordering::Relaxed);
    }

    /// Compatibility alias forwarding to [`Self::set_abr_caps`].
    pub fn set_rtc_target_caps(&self, max_kbps: u32, max_fps: u8) {
        let _ = self.set_abr_caps(max_kbps, max_fps);
    }

    /// Compatibility alias forwarding to [`Self::seed_abr_rate`].
    pub fn seed_rtc_rate(&self, kbps: u32, fps: u8) {
        self.seed_abr_rate(kbps, fps);
    }

    /// Returns the currently active video transport mode (`StreamPerFrame` vs `VelaRtc`).
    pub fn video_transport_mode(&self) -> rtc::VideoTransportMode {
        self.rtc_sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .video_transport_mode()
    }

    /// Returns the most recent `AbrAction` produced by `vela-rtc` GCC ABR 3.0 feedback, if any.
    pub fn latest_rtc_abr_action(&self) -> Option<AbrAction> {
        self.rtc_sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .latest_abr_action()
    }

    /// Returns live receiver-side `vela-rtc` FEC/NACK reassembler statistics.
    pub fn rtc_receiver_stats(&self) -> rtc::ReassemblerStats {
        self.rtc_receiver
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stats()
    }

    /// Returns live sender-side `vela-rtc` telemetry (mode switches, FEC/retransmit counts, GCC).
    pub fn rtc_sender_telemetry(&self) -> rtc::RtcSenderTelemetry {
        self.rtc_sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .telemetry()
    }

    /// Returns the Layer-1 wire bandwidth budget in kbps (before encoder overshoot compensation),
    /// suitable for feeding Layer-3 resolution scaling (`BppDrsController`) after subtracting audio.
    pub fn rtc_wire_budget_kbps(&self) -> u32 {
        self.rtc_sender_telemetry().wire_budget_kbps
    }

    fn sample_quic_loss_rate(&self, now: Instant) -> f64 {
        let (lost, sent, _, _) = self.conn.stats_snapshot_with_path();
        let mut state = self
            .rtc_quic_loss_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Ignore cold-start handshake/initial-IDR burst noise before 256 packets have flown.
        if sent < 256 {
            state.0 = lost;
            state.1 = sent;
            state.2 = 0.0;
            state.3 = now;
            return 0.0;
        }
        let delta_sent = sent.saturating_sub(state.1);
        let delta_lost = lost.saturating_sub(state.0);
        if delta_sent >= 64 {
            let denom = delta_sent.max(delta_lost) as f64;
            let raw = (delta_lost as f64 / denom).clamp(0.0, 1.0);
            state.0 = lost;
            state.1 = sent;
            state.3 = now;
            let smoothed = state.2 + (raw - state.2) * 0.35;
            state.2 = if smoothed < 1e-4 { 0.0 } else { smoothed };
        } else if delta_lost == 0
            && now.saturating_duration_since(state.3) >= Duration::from_secs(1)
        {
            // Decay stale loss toward zero during quiet/static desktop periods so a transient
            // startup blip never stays frozen long enough to trip sustained-loss timers.
            state.2 *= 0.5;
            if state.2 < 1e-4 {
                state.2 = 0.0;
            }
            state.3 = now;
        }
        state.2
    }

    /// Rebinds the underlying client UDP socket (direct QUIC) or notifies `iroh` of a network
    /// interface transition (Wi-Fi <-> 5G cellular roaming) for seamless QUIC migration, and
    /// re-anchors `vela-rtc` pacer, NACK ring, GCC trendline, router hysteresis, and reassembler.
    pub async fn rebind_network(&self) -> Result<(), TransportError> {
        self.rebind_network_ex(false).await
    }

    /// Rebinds the underlying client UDP socket / `iroh` network state with interface awareness:
    /// - `same_interface == true` (minor CGNAT port churn on the same network interface): rebinds
    ///   the socket cleanly WITHOUT tearing down GCC BWE, NACK ring, pacer, or forcing an IDR.
    /// - `same_interface == false` (real interface switch, e.g. Wi-Fi <-> 5G): increments
    ///   `path_epoch`, resets `vela-rtc` BWE/pacer/reassembler, and schedules a fresh roam IDR.
    pub async fn rebind_network_ex(&self, same_interface: bool) -> Result<(), TransportError> {
        let res = self.conn.rebind_network().await;
        if same_interface {
            return res;
        }
        let now = Instant::now();
        let identity = self.path_identity();
        let new_epoch = self.path_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        *self
            .last_path_identity
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = (identity, PathSwitchHysteresis::default());
        let (max_kbps, max_fps) = self.abr_caps();
        let raw_rtt = self.conn.rtt();
        let observed_rtt = (raw_rtt != QUIC_INITIAL_RTT && !raw_rtt.is_zero()).then_some(raw_rtt);
        let policy = initial_video_policy(
            identity.kind,
            observed_rtt,
            InitialVideoCapabilities {
                max_bitrate_kbps: max_kbps,
                max_fps,
            },
        );
        let (active_rtc, pacing_bps, abr_seq, abr_action) = {
            let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            sender.on_path_changed(
                new_epoch,
                policy.initial_bitrate_kbps,
                policy.initial_fps,
                now,
            );
            let abr_seq = self.abr_action_watch.reserve_seq();
            (
                sender.video_transport_mode() == rtc::VideoTransportMode::VelaRtc,
                sender.base_pacer_rate_bps(),
                abr_seq,
                sender.current_abr_action(),
            )
        };
        self.abr_action_watch.publish(abr_seq, abr_action);
        self.rtc_active_mode.store(active_rtc, Ordering::Relaxed);
        self.rtc_pacer_rate_bps.store(pacing_bps, Ordering::Relaxed);
        self.rtc_receiver
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reset_on_roam(now);
        self.rtc_estimated_jitter_us.store(0, Ordering::Relaxed);
        self.rtc_cwnd_srtt_tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let (lost, sent, _, _) = self.conn.stats_snapshot_with_path();
        *self
            .rtc_quic_loss_state
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = (lost, sent, 0.0, now);
        self.pending_stream_roam_idr.store(true, Ordering::Release);
        res
    }

    /// Installs an authorization callback invoked by `accept_file_stream` with
    /// `(transfer_id, size_bytes)` before any temp file is created on disk.
    pub fn set_file_transfer_authorizer<F>(&self, authorizer: F)
    where
        F: Fn(u64, u64) -> bool + Send + Sync + 'static,
    {
        *self
            .file_authorizer
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(authorizer));
    }

    /// Drains up to 128 recent confirmed disposable `(gop_id, frame_id)` drops in arrival order.
    /// Missing hints must be treated as unconfirmed gaps by downstream decoders.
    pub fn take_skipped_disposable_frames(&self) -> Vec<(u32, u32)> {
        std::mem::take(
            &mut *self
                .skipped_disposable_ids
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        )
        .into()
    }

    pub fn is_closed(&self) -> bool {
        self.conn.is_closed()
    }

    pub fn close(&self) {
        self.unlock_watch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel();
        self.conn.close();
    }

    pub async fn send_control(&self, msg: &ControlMessage) -> Result<(), TransportError> {
        // Defense-in-depth `ext_v3` gate: `v0.8.6` (`ext_version <= 2`) peers do not understand
        // discriminant 66 (`ClientMediaTelemetry`) and drop Stream 0 with
        // `UnknownControlDiscriminant(66)`. Drop silently when racing a reconnect to a legacy peer.
        if matches!(msg, ControlMessage::ClientMediaTelemetry { .. })
            && self.peer_ext_version() < PROTOCOL_EXTENSION_VERSION_V3
        {
            return Ok(());
        }
        // Defense-in-depth `ext_v5` gate: v0.8.0–v0.8.7 GA peers (`ext_version in 1..=4`) do not
        // understand discriminant 67 (`MediaCapabilitiesV2`) and would reject Stream 0 with
        // `UnknownControlDiscriminant(67)`. Drop silently when peer advertised `< V5`.
        if matches!(msg, ControlMessage::MediaCapabilitiesV2 { .. }) {
            let v = self.peer_ext_version();
            if v > 0 && v < PROTOCOL_EXTENSION_VERSION_V5 {
                return Ok(());
            }
        }
        let encoded = encode_control(msg)?;
        let mut send = self.ctrl_send.lock().await;
        if let ControlMessage::UnlockSessionRequest { request_id, .. } = msg {
            self.unlock_watch
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .prepare(*request_id);
            send.write_all(&encoded).await?;
            unlock::UnlockWatch::start(&self.unlock_watch, &self.conn);
            return Ok(());
        }
        send.write_all(&encoded).await
    }

    /// Receives the next Stream-0 control message (or urgent synthetic control translated from
    /// `0x1B InputBundle` discrete edges / `0x1C InputAck` gamepad rumble datagrams).
    ///
    /// Natively cancel-safe: partial header/body bytes read from Stream 0 are preserved inside
    /// `ctrl_recv`, so dropping the returned future inside `tokio::select!` or `tokio::time::timeout`
    /// never loses bytes or corrupts Stream-0 framing. Also auto-updates `peer_ext_version` on
    /// `ProtocolExtensionCapabilities` and `peer_media_flags` on `MediaCapabilitiesV2`.
    pub async fn recv_control(&self) -> Result<ControlMessage, TransportError> {
        let msg = if let Some(prefetched) = self.prefetched_control.lock().await.take() {
            prefetched
        } else {
            let mut injected = self.injected_control_rx.lock().await;
            if let Ok(synth) = injected.try_recv() {
                synth
            } else {
                let mut recv = self.ctrl_recv.lock().await;
                let mut injected_open = true;
                loop {
                    tokio::select! {
                        biased;
                        maybe_synth = injected.recv(), if injected_open => {
                            match maybe_synth {
                                Some(synth) => break synth,
                                None => injected_open = false,
                            }
                        }
                        res = recv.read_frame() => {
                            match res {
                                Ok(msg) => break msg,
                                Err(err) => {
                                    if let Some((code, reason)) = self.conn.application_close_detail() {
                                        if code == 401 {
                                            return Err(TransportError::Unauthorized(format!(
                                                "host rejected connection (401: {reason})"
                                            )));
                                        }
                                        if code == 0
                                            && matches!(
                                                reason.as_str(),
                                                "session handoff" | "server shutdown"
                                            )
                                        {
                                            return Err(TransportError::PeerShutdown(reason));
                                        }
                                        if code != 0 {
                                            return Err(TransportError::Tls(format!(
                                                "peer closed connection ({code}: {reason})"
                                            )));
                                        }
                                    }
                                    if self
                                        .unlock_watch
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .timed_out
                                    {
                                        return Err(TransportError::UnlockProbeTimeout);
                                    }
                                    return Err(err);
                                }
                            }
                        }
                    }
                }
            }
        };
        if let ControlMessage::ProtocolExtensionCapabilities { version, .. } = &msg {
            self.set_peer_ext_version(*version);
        }
        if let ControlMessage::MediaCapabilitiesV2 { media_flags, .. } = msg {
            self.set_peer_media_flags(media_flags);
        }
        unlock::UnlockWatch::observe(&self.unlock_watch, &msg);
        Ok(msg)
    }

    /// Sends one encoded video frame either via the path-adaptive `vela-rtc` FEC+pacer datagram
    /// engine (when peer negotiated `RtcMediaCapabilities` and WAN/5G routing is active) or via the
    /// zero-tax QUIC Stream-per-Frame path with GOP-epoch fencing. Returns `Ok(true)` when a PLI
    /// or reference-frame stall requests a fresh keyframe for the active GOP.
    ///
    /// Uses a 2-phase lock-free FEC encode pipeline (`prepare_frame_snapshot` under brief lock ->
    /// `prepare_frame_shards` completely outside `rtc_sender` mutex with bounded `spawn_blocking`
    /// offload for heavy FEC -> `commit_prepared_frame` under brief lock) so RS/SIMD encoding never
    /// blocks `0x18` TWCC feedback ingestion or pacer polling.
    pub async fn send_video_frame(
        &self,
        header: VideoFrameHeader,
        payload: Bytes,
    ) -> Result<bool, TransportError> {
        if self.rtc_peer_capable.load(Ordering::Acquire) {
            enum RtcSnapshotStep {
                UseStream,
                Skip {
                    needs_idr: bool,
                    pacer_delay_ms: u32,
                    cwnd_floor: u64,
                    entered_rtc: bool,
                },
                Prepare {
                    snapshot: rtc::FramePrepareSnapshot,
                    entered_rtc: bool,
                },
            }

            // Serialize concurrent `VelaRtc` frame sends so an offloaded keyframe never commits
            // after a newer P-frame from the same GOP and backpressure bounds in-flight work.
            let serial_guard = self.rtc_send_serial.lock().await;
            let now = Instant::now();
            let raw_rtt = self.conn.rtt();
            let is_usb = self.is_via_usb_bridge();
            let rtt = if is_usb && raw_rtt == QUIC_INITIAL_RTT {
                Duration::from_millis(1)
            } else {
                raw_rtt
            };
            let conn_max_dgram = self.conn.max_datagram_size();
            let quic_loss_rate = self.sample_quic_loss_rate(now);
            let srtt_jumped_2x = self
                .rtc_cwnd_srtt_tracker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .observe(now, rtt);

            // Phase 1 (brief lock): evaluate mode & snapshot FEC/ULP encode parameters.
            // Do not let unmeasured synthetic `QUIC_INITIAL_RTT` (50ms default before first ACK)
            // trigger `AutoPreferRtcOnWan` frame-#1 WAN cold-start into `VelaRtc` on direct LAN.
            let (step, active_rtc, pacing_bps, exited_rtc_needs_idr, abr_seq, abr_action) = {
                let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
                let prev_mode = sender.video_transport_mode();
                let mode = if should_defer_wan_cold_start_on_unmeasured_rtt(
                    raw_rtt,
                    is_usb,
                    sender.router().policy(),
                    prev_mode,
                ) {
                    prev_mode
                } else {
                    sender.evaluate_mode_with_seed(now, rtt, quic_loss_rate, conn_max_dgram, None)
                };
                let entered_rtc = prev_mode == rtc::VideoTransportMode::StreamPerFrame
                    && mode == rtc::VideoTransportMode::VelaRtc;
                let active = mode == rtc::VideoTransportMode::VelaRtc;
                let exited_needs_idr = !active && sender.take_pending_stream_exit_idr();
                if entered_rtc && !header.is_keyframe() {
                    // Abort of prior in-flight StreamPerFrame streams means a mid-GOP P-frame on
                    // VelaRtc would trigger a receiver reference-frame gap; fence on a clean IDR.
                    sender.arm_handoff_idr();
                }
                let bps = sender.base_pacer_rate_bps();
                let abr_seq = self.abr_action_watch.reserve_seq();
                let abr_action = sender.current_abr_action();
                let step = if active {
                    match sender.prepare_frame_snapshot(&header, payload.len(), now) {
                        rtc::FramePrepareDecision::Skip { needs_idr } => {
                            let tel = sender.telemetry();
                            let cwnd_floor = compute_gated_rtc_cwnd_floor_bytes(
                                true,
                                bps,
                                rtt,
                                tel.bandwidth_usage,
                                tel.active_loss_rate(),
                                srtt_jumped_2x,
                            );
                            RtcSnapshotStep::Skip {
                                needs_idr,
                                pacer_delay_ms: sender.pacer_ingress_backlog_delay_ms(),
                                cwnd_floor,
                                entered_rtc,
                            }
                        }
                        rtc::FramePrepareDecision::Prepare(snapshot) => RtcSnapshotStep::Prepare {
                            snapshot,
                            entered_rtc,
                        },
                    }
                } else {
                    RtcSnapshotStep::UseStream
                };
                (step, active, bps, exited_needs_idr, abr_seq, abr_action)
            };
            self.abr_action_watch.publish(abr_seq, abr_action);
            self.rtc_active_mode.store(active_rtc, Ordering::Relaxed);
            self.rtc_pacer_rate_bps.store(pacing_bps, Ordering::Relaxed);
            if exited_rtc_needs_idr {
                self.pending_stream_roam_idr.store(true, Ordering::Release);
            }

            match step {
                RtcSnapshotStep::UseStream => {
                    self.rtc_pacer_queue_delay_ms.store(0, Ordering::Relaxed);
                    self.rtc_cwnd_floor.store(0, Ordering::Relaxed);
                    drop(serial_guard);
                }
                RtcSnapshotStep::Skip {
                    mut needs_idr,
                    pacer_delay_ms,
                    cwnd_floor,
                    entered_rtc,
                } => {
                    self.rtc_pacer_queue_delay_ms
                        .store(pacer_delay_ms, Ordering::Relaxed);
                    self.rtc_cwnd_floor.store(cwnd_floor, Ordering::Relaxed);
                    if entered_rtc {
                        let mut state = self.send_video_state.lock().await;
                        state.abort_all_for_rtc_handoff();
                        if !header.is_keyframe() {
                            needs_idr = true;
                        }
                    }
                    return Ok(needs_idr);
                }
                RtcSnapshotStep::Prepare {
                    snapshot,
                    entered_rtc,
                } => {
                    if entered_rtc {
                        let mut state = self.send_video_state.lock().await;
                        state.abort_all_for_rtc_handoff();
                    }

                    // Phase 2 (LOCK-FREE): run SIMD RS FEC & shard packetization outside
                    // `self.rtc_sender`. Offload heavy FEC parity blocks to `spawn_blocking`
                    // with a bounded per-session permit; keep zero-parity and small P-frames inline.
                    let prepared = if rtc::should_offload_fec_sharding(
                        &header,
                        payload.len(),
                        snapshot.fec_loss,
                    ) {
                        let permit = self
                            .rtc_fec_offload_sem
                            .clone()
                            .acquire_owned()
                            .await
                            .map_err(|_| TransportError::Closed)?;
                        let payload_owned = payload.clone();
                        let header_copy = header;
                        tokio::task::spawn_blocking(move || {
                            let _permit = permit;
                            rtc::RtcSenderEngine::prepare_frame_shards(
                                header_copy,
                                &payload_owned,
                                snapshot,
                            )
                        })
                        .await
                        .map_err(|_| TransportError::Closed)??
                    } else {
                        rtc::RtcSenderEngine::prepare_frame_shards(header, &payload, snapshot)?
                    };

                    // Phase 3 (brief lock): commit pre-sharded datagrams to pacer & update CWND gate.
                    let commit_now = Instant::now();
                    let raw_commit_rtt = self.conn.rtt();
                    let commit_rtt =
                        if self.is_via_usb_bridge() && raw_commit_rtt == QUIC_INITIAL_RTT {
                            Duration::from_millis(1)
                        } else {
                            raw_commit_rtt
                        };
                    let commit_srtt_jumped_2x = self
                        .rtc_cwnd_srtt_tracker
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .observe(commit_now, commit_rtt);
                    let (
                        outcome,
                        pacer_delay_ms,
                        cwnd_floor,
                        active_rtc,
                        pacing_bps,
                        exited_needs_idr,
                    ) = {
                        let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
                        let outcome = sender.commit_prepared_frame(prepared, commit_now);
                        let tel = sender.telemetry();
                        let active = tel.mode == rtc::VideoTransportMode::VelaRtc;
                        let exited_needs_idr = !active
                            && (sender.take_pending_stream_exit_idr()
                                || (!outcome.is_committed() && !header.is_disposable()));
                        let bps = sender.base_pacer_rate_bps();
                        let floor = compute_gated_rtc_cwnd_floor_bytes(
                            active,
                            bps,
                            commit_rtt,
                            tel.bandwidth_usage,
                            tel.active_loss_rate(),
                            commit_srtt_jumped_2x,
                        );
                        let delay_ms = if active {
                            sender.pacer_ingress_backlog_delay_ms()
                        } else {
                            0
                        };
                        (outcome, delay_ms, floor, active, bps, exited_needs_idr)
                    };
                    self.rtc_active_mode.store(active_rtc, Ordering::Relaxed);
                    self.rtc_pacer_rate_bps.store(pacing_bps, Ordering::Relaxed);
                    self.rtc_pacer_queue_delay_ms
                        .store(pacer_delay_ms, Ordering::Relaxed);
                    self.rtc_cwnd_floor.store(cwnd_floor, Ordering::Relaxed);
                    if exited_needs_idr {
                        self.pending_stream_roam_idr.store(true, Ordering::Release);
                    }

                    let mut needs_idr = outcome.needs_idr() || exited_needs_idr;
                    if outcome.is_committed() {
                        if header.is_keyframe() {
                            self.pending_stream_roam_idr.store(false, Ordering::Release);
                        }
                        self.rtc_pacer_notify.notify_one();
                    }
                    if entered_rtc && !header.is_keyframe() {
                        needs_idr = true;
                    }
                    return Ok(needs_idr);
                }
            }
        } else {
            self.rtc_active_mode.store(false, Ordering::Relaxed);
            self.rtc_pacer_queue_delay_ms.store(0, Ordering::Relaxed);
            self.rtc_cwnd_floor.store(0, Ordering::Relaxed);
        }
        if self.pending_stream_roam_idr.load(Ordering::Acquire) {
            if header.is_keyframe() {
                self.pending_stream_roam_idr.store(false, Ordering::Release);
            } else {
                // Establish a fresh GOP IDR on StreamPerFrame immediately after path roaming.
                return Ok(true);
            }
        }
        self.send_video_frame_inner(header, payload, None).await
    }

    /// Consumes the pending stream-mode roam IDR flag (`true` once after a path change or rebind).
    pub fn take_pending_stream_roam_idr(&self) -> bool {
        self.pending_stream_roam_idr.swap(false, Ordering::AcqRel)
    }

    /// Lock-free (~1ns atomic load) queued `VelaRtc` pacer delay in milliseconds (`0` on LAN
    /// `StreamPerFrame` sessions) so host capture ingress can skip raw frames before encoding
    /// when a constrained 5G/WAN pacer builds backlog without ever breaking HEVC reference chains.
    pub fn rtc_pacer_queue_delay_ms(&self) -> u32 {
        self.rtc_pacer_queue_delay_ms.load(Ordering::Relaxed)
    }

    async fn send_video_frame_inner(
        &self,
        header: VideoFrameHeader,
        payload: Bytes,
        open_uni_hook: Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    ) -> Result<bool, TransportError> {
        let now = Instant::now();
        let rtt = self.conn.rtt();
        let payload_bytes = payload.len();
        let (captured_epoch, mut needs_idr) = {
            let mut state = self.send_video_state.lock().await;
            match state.prepare_frame(&header, now, rtt) {
                Some(pair) => pair,
                None => return Ok(false),
            }
        };

        let mut head = BytesMut::with_capacity(1 + VideoFrameHeader::WIRE_LEN);
        header.encode(&mut head);
        let head = head.freeze();

        if let Some((entered_tx, release_rx)) = open_uni_hook {
            let _ = entered_tx.send(());
            let _ = release_rx.await;
        }

        // Open the QUIC unidirectional stream with a bounded timeout so uni-stream quota
        // exhaustion never hangs keyframe recovery indefinitely.
        let mut uni = match tokio::time::timeout(VIDEO_OPEN_UNI_TIMEOUT, self.conn.open_uni()).await
        {
            Ok(Ok(uni)) => uni,
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                let mut state = self.send_video_state.lock().await;
                if state.note_open_uni_timeout() {
                    needs_idr = true;
                }
                return Ok(needs_idr);
            }
        };

        // Re-check GOP epoch under lock BEFORE spawning/inserting so an obsolete frame that
        // raced `open_uni().await` behind a newer GOP IDR is reset rather than transmitted.
        let mut state = self.send_video_state.lock().await;
        if !state.is_epoch_current(header.gop_id, captured_epoch) {
            uni.reset(1);
            return Ok(needs_idr);
        }

        // Assign strictly higher priority to newer GOP epochs so a recovery GOP IDR (and its
        // frames) strictly outranks any draining prior-GOP IDR, while preserving strictly
        // decreasing priority per frame within the active GOP and keeping `StillFrame`
        // (`-(i32::MAX / 2)`) strictly lower than all video frames.
        let rel_frame_id = header
            .frame_id
            .saturating_sub(state.active_gop_base_frame_id);
        let video_priority = compute_video_stream_priority(captured_epoch, rel_frame_id);
        uni.set_priority(video_priority);
        let pacer_plan = compute_stream_burst_pacer_plan(
            payload_bytes,
            header.is_keyframe(),
            self.is_audio_tx_recently_active(now),
            self.stream_pacing_target_kbps.load(Ordering::Relaxed),
            self.stream_pacing_target_fps.load(Ordering::Relaxed),
        );
        let handle = tokio::spawn(async move {
            // `ResetOnDropStream` ensures that if this task is aborted (stalled disposable frame
            // or obsolete GOP), QUIC explicitly sends `RESET_STREAM(1)` instead of an implicit FIN.
            let mut guard = ResetOnDropStream::new(uni);
            if guard.write_paced(&head, &payload, pacer_plan).await.is_ok() {
                guard.finish_and_await_delivery().await;
            } else {
                guard.reset(1);
            }
        });

        state.in_flight.push(InFlightStream {
            gop_id: header.gop_id,
            is_keyframe: header.is_keyframe(),
            is_disposable: header.is_disposable(),
            payload_bytes,
            started_at: now,
            abort_handle: handle.abort_handle(),
        });
        Ok(needs_idr)
    }

    /// Sends a lossless/high-quality 4:4:4 still overlay image (Hybrid Still-Sharpness) at a QUIC
    /// stream priority strictly below live video (`-(i32::MAX / 2)`) so it never starves 120fps video.
    pub async fn send_still_frame(
        &self,
        header: StillFrameHeader,
        payload: Bytes,
    ) -> Result<(), TransportError> {
        let mut head = BytesMut::with_capacity(1 + StillFrameHeader::WIRE_LEN);
        header.encode(&mut head);
        let mut uni = self.conn.open_uni().await?;
        uni.set_priority(-(i32::MAX / 2));
        uni.write_all(&head).await?;
        uni.write_all(&payload).await?;
        uni.finish();
        Ok(())
    }

    /// Records the peer's negotiated `ProtocolExtensionCapabilities.version` (monotonic max).
    pub fn set_peer_ext_version(&self, version: u16) {
        self.peer_ext_version.fetch_max(version, Ordering::AcqRel);
    }

    /// Returns the peer's negotiated `ProtocolExtensionCapabilities.version` (`0` if unadvertised).
    pub fn peer_ext_version(&self) -> u16 {
        self.peer_ext_version.load(Ordering::Acquire)
    }

    /// Returns `true` when the peer negotiated v3 extensions (`peer_ext_version >= 3`) AND the
    /// live QUIC connection supports `>= 1080` B unreliable datagrams for `0x19` redundant audio.
    pub fn can_send_audio_datagram(&self) -> bool {
        self.peer_ext_version() >= PROTOCOL_EXTENSION_VERSION_V3
            && self
                .conn
                .max_datagram_size()
                .is_some_and(|m| m >= RTC_MAX_DATAGRAM_BYTES)
    }

    /// Returns `true` when the peer negotiated v3 extensions (`peer_ext_version >= 3`), enabling
    /// persistent `0x05` `FastInputOp::PointerButton (6)` and `FastInputOp::Key (7)`.
    pub fn supports_fast_input_v3(&self) -> bool {
        self.peer_ext_version() >= PROTOCOL_EXTENSION_VERSION_V3
    }

    /// Returns `true` when the peer negotiated v4 extensions (`peer_ext_version >= 4`), enabling
    /// dual-path speculative `0x15` + reliable `0x05` gamepad edge delivery with receiver dedup.
    pub fn supports_gamepad_dual_path_v4(&self) -> bool {
        self.peer_ext_version() >= PROTOCOL_EXTENSION_VERSION_V4
    }

    /// Returns `(pointer_delta_dgram_sent, pointer_delta_stream_sent)` counts for this session.
    pub fn pointer_delta_transport_counts(&self) -> (u32, u32) {
        (
            self.pointer_delta_dgram_sent.load(Ordering::Relaxed),
            self.pointer_delta_stream_sent.load(Ordering::Relaxed),
        )
    }

    fn audio_red_loss_and_burst(&self, is_client_uplink: bool) -> (f64, f64) {
        let now = Instant::now();
        let quic_loss = self.sample_quic_loss_rate(now);
        let (rtc_tx_loss, rtc_tx_burst) = {
            let sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            let tel = sender.telemetry();
            let proactive_wan_probe_red = compute_proactive_wan_audio_red_loss(
                is_client_uplink,
                tel.mode,
                self.conn.rtt(),
                sender.gcc().rtt_jitter_ewma_ms(),
                sender.gcc().phase(),
                sender.is_micro_probing(),
                tel.wire_budget_kbps,
            );
            (
                tel.observed_loss_rate.max(proactive_wan_probe_red),
                sender.burst_mean_len(),
            )
        };
        if is_client_uplink {
            let (rx_loss, rx_burst) = {
                let rx = self.rtc_receiver.lock().unwrap_or_else(|e| e.into_inner());
                let ge = rx.gilbert_elliott_estimate();
                (rx.observed_loss_rate(), ge.mean_burst_len)
            };
            (
                quic_loss.max(rtc_tx_loss).max(rx_loss),
                rtc_tx_burst.max(rx_burst),
            )
        } else {
            (quic_loss.max(rtc_tx_loss), rtc_tx_burst)
        }
    }

    /// Attempts to send a Wave 1A adaptive `0x`/`1x`/`2x` RED `AudioDatagram` (`0x19` / `0x1A`)
    /// when `MEDIA_CAP_AUDIO_DATAGRAM_V1` is negotiated.
    fn try_send_audio_red_datagram(
        &self,
        kind: DatagramKind,
        header: AudioFrameHeader,
        payload: &Bytes,
    ) -> Result<bool, TransportError> {
        if (self.peer_media_flags() & MEDIA_CAP_AUDIO_DATAGRAM_V1) == 0
            || header.codec != AudioCodec::Opus
            || payload.is_empty()
            || payload.len() > AudioDatagram::MAX_PRIMARY_ONLY_PAYLOAD
        {
            return Ok(false);
        }
        let Some(max_dgram) = self.conn.max_datagram_size() else {
            return Ok(false);
        };
        let cap = max_dgram.min(RTC_MAX_DATAGRAM_BYTES);
        if cap < AudioDatagram::FIXED_HEADER_LEN + payload.len() {
            return Ok(false);
        }
        let is_client_uplink = kind == DatagramKind::ClientAudioFrame;
        let (loss_rate, mean_burst) = self.audio_red_loss_and_burst(is_client_uplink);
        let dg = {
            let red_mutex = if is_client_uplink {
                &self.client_audio_red_tx
            } else {
                &self.audio_red_tx
            };
            let mut red_state = red_mutex.lock().unwrap_or_else(|e| e.into_inner());
            red_state.build_datagram(kind, header, payload.clone(), loss_rate, mean_burst, cap)?
        };
        let mut buf = BytesMut::with_capacity(dg.wire_len());
        dg.encode(&mut buf)?;
        let wire = buf.freeze();
        if self.conn.datagram_send_buffer_space() < wire.len() {
            return Ok(false);
        }
        match self.conn.send_datagram(wire) {
            Ok(()) => Ok(true),
            Err(err) if self.conn.is_closed() => Err(err),
            Err(_) => Ok(false),
        }
    }

    /// Attempts to send an Opus audio frame as a v0.8.7 GA redundant `0x19 AudioFrameDatagram`
    /// (`<= 1080 B`). Returns `Ok(true)` if sent via datagram, or `Ok(false)` if ineligible
    /// (legacy peer `ext_version < 3`, small datagram MTU, non-Opus codec, oversized payload, or
    /// datagram buffer full) so caller falls back cleanly to the reliable `0x03` uni-stream.
    pub fn try_send_audio_datagram(
        &self,
        header: AudioFrameHeader,
        payload: &Bytes,
        frame_10ms: bool,
    ) -> Result<bool, TransportError> {
        let clear_prev = || {
            *self
                .last_audio_dgram_opus
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
        };
        if header.codec != AudioCodec::Opus || !self.can_send_audio_datagram() {
            clear_prev();
            return Ok(false);
        }
        if payload.is_empty()
            || !header.sample_rate.is_multiple_of(1_000)
            || !(1..=2).contains(&header.channels)
        {
            clear_prev();
            return Ok(false);
        }
        let Ok(sr_khz) = u8::try_from(header.sample_rate / 1_000) else {
            clear_prev();
            return Ok(false);
        };
        if !AudioFrameDatagram::is_valid_sample_rate_khz(sr_khz) {
            clear_prev();
            return Ok(false);
        }
        if AudioFrameDatagram::FIXED_HEADER_LEN + payload.len() > RTC_MAX_DATAGRAM_BYTES {
            clear_prev();
            return Ok(false);
        }

        let prev_opus = {
            let prev_guard = self
                .last_audio_dgram_opus
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            prev_guard
                .as_ref()
                .filter(|(prev_seq, prev_bytes)| {
                    prev_seq.wrapping_add(1) == header.seq
                        && AudioFrameDatagram::FIXED_HEADER_LEN + payload.len() + prev_bytes.len()
                            <= RTC_MAX_DATAGRAM_BYTES
                })
                .map(|(_, b)| b.clone())
                .unwrap_or_default()
        };

        let dg = AudioFrameDatagram {
            seq: header.seq,
            pts_us: header.pts_us,
            sample_rate_khz: sr_khz,
            channels: header.channels,
            flags: if frame_10ms {
                AUDIO_DGRAM_FLAG_FRAME_10MS
            } else {
                0
            },
            curr_opus: payload.clone(),
            prev_opus,
        };
        let wire_len = dg.wire_len();
        if self.conn.datagram_send_buffer_space() < wire_len {
            clear_prev();
            return Ok(false);
        }
        let mut wire = BytesMut::with_capacity(wire_len);
        dg.encode(&mut wire)?;
        if self.conn.send_datagram(wire.freeze()).is_ok() {
            *self
                .last_audio_dgram_opus
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some((header.seq, payload.clone()));
            Ok(true)
        } else {
            clear_prev();
            Ok(false)
        }
    }

    /// Sends one encoded audio packet:
    /// - When `MEDIA_CAP_AUDIO_DATAGRAM_V1` (V5) is negotiated and Opus payload `<= 1058 B`,
    ///   sends via `0x19 AudioDatagram` with adaptive `0x`/`1x`/`2x` RED (`<= 1080 B`).
    /// - Otherwise when `peer_ext_version >= 3` (v0.8.7 GA) and `max_datagram >= 1080`, sends via
    ///   redundant `0x19 AudioFrameDatagram` (`<= 1080 B`).
    /// - Falls back cleanly to unidirectional QUIC stream `0x03` otherwise.
    pub async fn send_audio_frame(
        &self,
        header: AudioFrameHeader,
        payload: Bytes,
    ) -> Result<(), TransportError> {
        self.send_audio_frame_with_cadence(header, payload, false)
            .await
    }

    /// Like [`Self::send_audio_frame`], tagging `AUDIO_DGRAM_FLAG_FRAME_10MS` when `frame_10ms`
    /// is `true` so v0.8.7 GA `0x19` redundancy recovery computes exact 10ms `prev_opus` timestamps.
    pub async fn send_audio_frame_with_cadence(
        &self,
        header: AudioFrameHeader,
        payload: Bytes,
        frame_10ms: bool,
    ) -> Result<(), TransportError> {
        if payload.len() > MAX_AUDIO_FRAME_BYTES {
            return Err(TransportError::Protocol(
                vela_protocol::ProtocolError::MessageTooLarge(payload.len()),
            ));
        }
        let elapsed_ms = (self.session_started_at.elapsed().as_millis() as u64).max(1);
        self.last_audio_tx_elapsed_ms
            .store(elapsed_ms, Ordering::Relaxed);
        if (self.peer_media_flags() & MEDIA_CAP_AUDIO_DATAGRAM_V1) != 0 {
            if self.try_send_audio_red_datagram(DatagramKind::AudioFrame, header, &payload)? {
                return Ok(());
            }
        } else if self.try_send_audio_datagram(header, &payload, frame_10ms)? {
            return Ok(());
        }
        let mut head = BytesMut::with_capacity(1 + AudioFrameHeader::WIRE_LEN);
        header.encode(&mut head);
        let mut uni = self.conn.open_uni().await?;
        uni.set_priority(i32::MAX);
        uni.write_all(&head).await?;
        uni.write_all(&payload).await?;
        uni.finish();
        Ok(())
    }

    /// Sends one encoded Client -> Host virtual-microphone audio packet:
    /// - Uses `0x1A ClientAudioFrame` `AudioDatagram` with adaptive `0x`/`1x`/`2x` RED when
    ///   `MEDIA_CAP_AUDIO_DATAGRAM_V1` is negotiated and Opus payload fits `<= 1058 B`.
    /// - Falls back cleanly to `UniStreamKind::ClientAudioFrame (0x08)` otherwise.
    pub async fn send_client_audio_frame(
        &self,
        header: AudioFrameHeader,
        payload: Bytes,
    ) -> Result<(), TransportError> {
        if payload.len() > MAX_AUDIO_FRAME_BYTES {
            return Err(TransportError::Protocol(
                vela_protocol::ProtocolError::MessageTooLarge(payload.len()),
            ));
        }
        if self.try_send_audio_red_datagram(DatagramKind::ClientAudioFrame, header, &payload)? {
            return Ok(());
        }
        let mut head = BytesMut::with_capacity(1 + AudioFrameHeader::WIRE_LEN);
        header.encode_client_audio(&mut head);
        let mut uni = self.conn.open_uni().await?;
        uni.set_priority(i32::MAX);
        uni.write_all(&head).await?;
        uni.write_all(&payload).await?;
        uni.finish();
        Ok(())
    }

    /// Receives the next Client -> Host virtual-microphone audio packet (`0x08` or `0x1A`).
    pub async fn recv_client_audio_frame(
        &self,
    ) -> Result<(AudioFrameHeader, Bytes), TransportError> {
        self.client_audio_rx
            .lock()
            .await
            .recv()
            .await
            .ok_or(TransportError::Closed)
    }

    /// Sends a low-priority offloaded binary asset (`UniStreamKind::BinaryAsset = 0x07`, e.g.
    /// app icon, window thumbnail, or clipboard image) at QUIC priority `-(i32::MAX / 2)`
    /// strictly below live video so bulk assets never starve 120fps frames or control traffic.
    pub async fn send_binary_asset(
        &self,
        mut header: AssetFrameHeader,
        payload: Bytes,
    ) -> Result<(), TransportError> {
        if payload.len() > MAX_BINARY_ASSET_BYTES {
            return Err(TransportError::Protocol(
                vela_protocol::ProtocolError::MessageTooLarge(payload.len()),
            ));
        }
        header.payload_len = payload.len() as u32;
        let mut head = BytesMut::with_capacity(1 + AssetFrameHeader::WIRE_LEN);
        header.encode(&mut head);
        let mut uni = self.conn.open_uni().await?;
        uni.set_priority(-(i32::MAX / 2));
        uni.write_all(&head).await?;
        if !payload.is_empty() {
            uni.write_all(&payload).await?;
        }
        uni.finish();
        Ok(())
    }

    /// Receives the next offloaded low-priority binary asset (`0x07`).
    pub async fn recv_binary_asset(&self) -> Result<(AssetFrameHeader, Bytes), TransportError> {
        self.asset_rx
            .lock()
            .await
            .recv()
            .await
            .ok_or(TransportError::Closed)
    }

    /// Streams a local file to the peer over a secondary bidirectional QUIC stream prefixed with
    /// `BIDI_STREAM_FILE_TRANSFER (0x04)`. Streams in 64 KiB chunks, computes SHA-256 on the fly
    /// without buffering the file in RAM, and waits for a 1-byte `0x01` acknowledgment.
    pub async fn send_file_stream(
        &self,
        transfer_id: u64,
        path: &Path,
    ) -> Result<(u64, String), TransportError> {
        self.send_file_stream_with_progress(transfer_id, path, |_, _| {})
            .await
    }

    /// Streams a local file to the peer over `0x04` and invokes `on_progress(bytes_done, total_bytes)`
    /// on a throttled cadence (`>= 512 KiB` transferred OR `>= 250ms` elapsed) for intermediate
    /// chunks (`bytes_done < total_bytes`).
    pub async fn send_file_stream_with_progress<F>(
        &self,
        transfer_id: u64,
        path: &Path,
        mut on_progress: F,
    ) -> Result<(u64, String), TransportError>
    where
        F: FnMut(u64, u64),
    {
        let path_owned = path.to_path_buf();
        let (mut file, size_bytes) = tokio::task::spawn_blocking(move || {
            let f = std::fs::File::open(&path_owned)?;
            let len = f.metadata()?.len();
            Ok::<_, std::io::Error>((f, len))
        })
        .await
        .map_err(|e| TransportError::FileTransfer(format!("file open task failed: {e}")))??;

        let header = FileStreamHeader {
            transfer_id,
            size_bytes,
        };
        let mut head = BytesMut::with_capacity(1 + FileStreamHeader::WIRE_LEN);
        header.encode(&mut head);

        let (mut send, mut recv) = self.conn.open_bi().await?;
        // Strict background bulk priority: below Audio (`i32::MAX`), Control (`i32::MAX - 1`),
        // Video (`<= -1`), and Still/BinaryAsset (`-(i32::MAX / 2)`) so file transfers never starve FPS.
        send.set_priority(i32::MIN + 1);
        send.write_all(&head).await?;

        let mut hasher = Sha256::new();
        let mut remaining = size_bytes;
        let mut bytes_done = 0u64;
        let mut last_reported_bytes = 0u64;
        let mut last_reported_at = Instant::now();
        let mut buf = vec![0u8; FILE_STREAM_CHUNK_BYTES];

        while remaining > 0 {
            let to_read = (remaining as usize).min(FILE_STREAM_CHUNK_BYTES);
            let (f, b, n) = tokio::task::spawn_blocking(move || {
                let n = file.read(&mut buf[..to_read])?;
                Ok::<_, std::io::Error>((file, buf, n))
            })
            .await
            .map_err(|e| TransportError::FileTransfer(format!("file read task failed: {e}")))??;
            file = f;
            buf = b;
            if n == 0 {
                send.reset(1);
                return Err(TransportError::FileTransfer(format!(
                    "unexpected EOF while streaming file ({remaining} bytes remaining)"
                )));
            }
            hasher.update(&buf[..n]);
            send.write_all(&buf[..n]).await?;
            remaining -= n as u64;
            bytes_done += n as u64;

            if remaining > 0 {
                let now = Instant::now();
                let delta_bytes = bytes_done.saturating_sub(last_reported_bytes);
                let elapsed = now.saturating_duration_since(last_reported_at);
                if delta_bytes >= FILE_PROGRESS_MIN_BYTES || elapsed >= FILE_PROGRESS_MIN_INTERVAL {
                    last_reported_bytes = bytes_done;
                    last_reported_at = now;
                    on_progress(bytes_done, size_bytes);
                }
            }
        }
        send.finish();

        let mut ack = [0u8; 1];
        recv.read_exact(&mut ack).await?;
        if ack[0] != FILE_STREAM_ACK_OK {
            return Err(TransportError::FileTransfer(format!(
                "peer rejected file stream with ack 0x{:02x}",
                ack[0]
            )));
        }

        let digest: [u8; 32] = hasher.finalize().into();
        Ok((size_bytes, format_fingerprint_hex(&digest)))
    }

    /// Accepts one incoming secondary bidirectional QUIC file transfer stream, validates the
    /// `0x04` magic byte, streams chunks directly into a temp file inside `dest_dir` (never
    /// buffering the whole file in RAM), verifies exact byte count, writes the `0x01` ack,
    /// and returns `(transfer_id, temp_file_path, size_bytes, sha256_hex)`.
    pub async fn accept_file_stream(
        &self,
        dest_dir: &Path,
    ) -> Result<(u64, PathBuf, u64, String), TransportError> {
        let (mut send, mut recv) = self.conn.accept_bi().await?;

        let mut magic = [0u8; 1];
        recv.read_exact(&mut magic).await?;
        if magic[0] != BIDI_STREAM_FILE_TRANSFER {
            let _ = send.write_all(&[0x00]).await;
            send.finish();
            return Err(TransportError::Protocol(
                vela_protocol::ProtocolError::UnknownStreamKind(magic[0]),
            ));
        }

        let mut hdr_buf = [0u8; FileStreamHeader::WIRE_LEN];
        recv.read_exact(&mut hdr_buf).await?;
        let header = FileStreamHeader::decode_body(&hdr_buf)?;

        if header.size_bytes > MAX_INCOMING_FILE_BYTES {
            let _ = send.write_all(&[0x00]).await;
            send.finish();
            recv.stop(1);
            return Err(TransportError::FileTransfer(format!(
                "file size {} exceeds maximum allowed {} bytes",
                header.size_bytes, MAX_INCOMING_FILE_BYTES
            )));
        }

        let authorizer = self
            .file_authorizer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(auth) = authorizer
            && !auth(header.transfer_id, header.size_bytes)
        {
            let _ = send.write_all(&[0x00]).await;
            send.finish();
            recv.stop(1);
            return Err(TransportError::FileTransfer(format!(
                "incoming file transfer {} ({} bytes) was not authorized",
                header.transfer_id, header.size_bytes
            )));
        }

        let dest_owned = dest_dir.to_path_buf();
        let transfer_id = header.transfer_id;
        let create_res = tokio::task::spawn_blocking(move || {
            ensure_safe_dest_dir(&dest_owned)?;
            let pid = std::process::id();
            for _ in 0..64 {
                let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
                let mut rnd = [0u8; 8];
                let rand_u64 = if getrandom::getrandom(&mut rnd).is_ok() {
                    u64::from_le_bytes(rnd)
                } else {
                    seq.wrapping_mul(0x9E37_79B9_7F4A_7C15)
                };
                let candidate = dest_owned.join(format!(
                    "vela_xfer_{transfer_id}_{pid}_{seq}_{rand_u64:016x}.part"
                ));
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt;
                    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
                    opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
                }
                match opts.open(&candidate) {
                    Ok(f) => {
                        if let Ok(meta) = f.metadata()
                            && is_symlink_or_reparse_point(&meta)
                        {
                            drop(f);
                            let _ = std::fs::remove_file(&candidate);
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "refusing to write to symlink or reparse point",
                            ));
                        }
                        return Ok::<_, std::io::Error>(IncomingPart {
                            file: f,
                            path: StagedPath(candidate),
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                }
            }
            Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "could not allocate unique temp file",
            ))
        })
        .await;
        let mut part = match create_res {
            Ok(Ok(part)) => part,
            Ok(Err(io_err)) => {
                let _ = send.write_all(&[0x00]).await;
                send.finish();
                recv.stop(1);
                return Err(TransportError::Io(io_err));
            }
            Err(join_err) => {
                let _ = send.write_all(&[0x00]).await;
                send.finish();
                recv.stop(1);
                return Err(TransportError::FileTransfer(format!(
                    "temp file create task failed: {join_err}"
                )));
            }
        };

        let mut hasher = Sha256::new();
        let mut received: u64 = 0;
        let mut buf = vec![0u8; FILE_STREAM_CHUNK_BYTES];

        while received < header.size_bytes {
            let want = ((header.size_bytes - received) as usize).min(FILE_STREAM_CHUNK_BYTES);
            let n = match recv.read(&mut buf[..want]).await {
                Ok(Some(n)) if n > 0 => n,
                Ok(_) => {
                    let _ = send.write_all(&[0x00]).await;
                    send.finish();
                    return Err(TransportError::FileTransfer(format!(
                        "truncated file stream: expected {} bytes, got {received}",
                        header.size_bytes
                    )));
                }
                Err(e) => {
                    return Err(TransportError::FileTransfer(format!(
                        "file stream read error: {e}"
                    )));
                }
            };
            hasher.update(&buf[..n]);
            let write_res = tokio::task::spawn_blocking(move || {
                part.file.write_all(&buf[..n])?;
                Ok::<_, std::io::Error>((part, buf))
            })
            .await;
            match write_res {
                Ok(Ok((p, b))) => {
                    part = p;
                    buf = b;
                    received += n as u64;
                }
                Ok(Err(io_err)) => {
                    let _ = send.write_all(&[0x00]).await;
                    send.finish();
                    return Err(TransportError::Io(io_err));
                }
                Err(join_err) => {
                    let _ = send.write_all(&[0x00]).await;
                    send.finish();
                    return Err(TransportError::FileTransfer(format!(
                        "file write task failed: {join_err}"
                    )));
                }
            }
        }

        // Verify the peer sent EOF cleanly with no unexpected trailing bytes.
        let mut extra = [0u8; 1];
        match recv.read(&mut extra).await {
            Ok(None) => {}
            Ok(Some(_)) => {
                let _ = send.write_all(&[0x00]).await;
                send.finish();
                return Err(TransportError::FileTransfer(
                    "file stream exceeded declared size_bytes".into(),
                ));
            }
            Err(e) => {
                return Err(TransportError::FileTransfer(format!(
                    "file stream EOF check error: {e}"
                )));
            }
        }

        let mut temp_path = tokio::task::spawn_blocking(move || {
            part.file.flush()?;
            drop(part.file);
            Ok::<_, std::io::Error>(part.path)
        })
        .await
        .map_err(|e| TransportError::FileTransfer(format!("file flush task failed: {e}")))??;

        send.write_all(&[FILE_STREAM_ACK_OK]).await?;
        send.finish();
        // Wait for the QUIC peer to acknowledge the 1-byte ack + FIN so an immediate
        // session close on the receiver side never races ahead of the ack packet.
        let _ = tokio::time::timeout(Duration::from_secs(5), send.stopped()).await;

        let digest: [u8; 32] = hasher.finalize().into();
        Ok((
            header.transfer_id,
            // Transfer ownership only after the staging ACK was written.
            std::mem::take(&mut temp_path.0),
            received,
            format_fingerprint_hex(&digest),
        ))
    }

    /// Non-blocking lock-free `0x15` QUIC datagram send for eligible idempotent motion packets
    /// (`PointerMove`, cumulative `PointerDelta`, steady-flag `Stylus`, steady-analog `GamepadState`).
    ///
    /// Returns:
    /// - `Ok(true)` if sent immediately via `conn.send_datagram`.
    /// - `Ok(false)` if the packet requires the reliable `0x05` stream or datagram space is full
    ///   (without mutating stylus/gamepad transition state so a subsequent `send_fast_input`
    ///   fallback classifies it identically).
    pub fn try_send_fast_input_datagram(
        &self,
        mut pkt: FastInputPacket,
    ) -> Result<bool, TransportError> {
        if self.conn.is_closed() {
            return Err(TransportError::Closed);
        }
        if self
            .conn
            .max_datagram_size()
            .is_none_or(|max| max < FastInputDatagram::WIRE_LEN)
            || self.conn.datagram_send_buffer_space() < FastInputDatagram::WIRE_LEN
        {
            return Ok(false);
        }

        let mut pending_gamepad_update: Option<(usize, LastGamepadWireState)> = None;
        let is_pointer_delta = pkt.op == FastInputOp::PointerDelta as u8;
        let eligible = match pkt.op_kind() {
            Ok(FastInputOp::PointerMove) => true,
            Ok(FastInputOp::PointerDelta) => (pkt.flags & POINTER_DELTA_FLAG_CUMULATIVE) != 0,
            Ok(FastInputOp::Stylus) => {
                let guard = self
                    .last_stylus_flags
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                *guard == Some(pkt.flags)
            }
            Ok(FastInputOp::GamepadState) => {
                let slot = (pkt.flags & GAMEPAD_FLAG_SLOT_MASK) as usize;
                let force_reliable = (pkt.flags & GAMEPAD_FLAG_RELIABLE_EDGE) != 0;
                let sanitize = |v: f32| {
                    if v.is_finite() {
                        let c = v.clamp(-1.0, 1.0);
                        if c == 0.0 { 0.0 } else { c }
                    } else {
                        0.0
                    }
                };
                let lx = sanitize(pkt.f0);
                let ly = sanitize(pkt.f1);
                let rx = sanitize(pkt.f2);
                let ry = sanitize(pkt.f3);
                let (lt, rt) = unpack_gamepad_triggers(pkt.f4);
                let guard = self
                    .last_gamepad_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(prev) = guard[slot] {
                    let buttons_same = prev.buttons == pkt.aux;
                    let returned_to_zero = prev.analog_returned_to_zero(lx, ly, rx, ry, lt, rt);
                    if !force_reliable && buttons_same && !returned_to_zero {
                        pkt.flags =
                            (pkt.flags & !GAMEPAD_FLAG_GEN_MASK) | encode_gamepad_gen(prev.gen_val);
                        pending_gamepad_update = Some((
                            slot,
                            LastGamepadWireState {
                                buttons: pkt.aux,
                                lx,
                                ly,
                                rx,
                                ry,
                                lt,
                                rt,
                                gen_val: prev.gen_val,
                            },
                        ));
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
            _ => false,
        };

        if !eligible {
            return Ok(false);
        }

        let sent = {
            let mut seq_guard = self
                .fast_input_dgram_seq
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let seq = *seq_guard;
            let dg = FastInputDatagram { seq, packet: pkt };
            let mut wire = [0u8; FastInputDatagram::WIRE_LEN];
            dg.encode(&mut wire);
            if self
                .conn
                .send_datagram(Bytes::copy_from_slice(&wire))
                .is_ok()
            {
                *seq_guard = seq.wrapping_add(1);
                true
            } else {
                false
            }
        };
        if sent {
            if is_pointer_delta {
                self.pointer_delta_dgram_sent
                    .fetch_add(1, Ordering::Relaxed);
            }
            if let Some((slot, next_state)) = pending_gamepad_update {
                let mut guard = self
                    .last_gamepad_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if guard[slot].is_some_and(|cur| cur.gen_val == next_state.gen_val) {
                    guard[slot] = Some(next_state);
                }
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Sends a discrete input edge bundled with optional pointer/gamepad snapshots via
    /// `0x1B InputBundleDatagram` when `MEDIA_CAP_INPUT_BUNDLE_V1` is negotiated (maintaining a
    /// K=6 unacked edge ring with 1x immediate + 1x 5ms decorrelated delivery retired on `0x1C`),
    /// falling back transparently to Stream-0 `ControlMessage::Input` / `send_fast_input` for
    /// legacy peers.
    pub async fn send_input_bundle_edge(
        &self,
        edge: InputBundleEdge,
        pointer_state: Option<InputBundlePointerState>,
        gamepad_state: Option<InputBundleGamepadState>,
    ) -> Result<(), TransportError> {
        if (self.peer_media_flags() & MEDIA_CAP_INPUT_BUNDLE_V1) != 0
            && let Some(max_dgram) = self.conn.max_datagram_size()
        {
            let cap = max_dgram
                .min(RTC_MAX_DATAGRAM_BYTES)
                .min(self.conn.datagram_send_buffer_space());
            let bundle_opt = {
                let mut tx = self
                    .input_bundle_tx
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                tx.try_push_edge_and_build(
                    edge,
                    pointer_state,
                    gamepad_state,
                    0,
                    Instant::now(),
                    cap,
                )
            };
            if let Some(bundle) = bundle_opt {
                let mut buf = BytesMut::with_capacity(bundle.wire_len());
                bundle.encode(&mut buf)?;
                let wire = buf.freeze();
                if self.conn.datagram_send_buffer_space() >= wire.len()
                    && self.conn.send_datagram(wire).is_ok()
                {
                    self.input_bundle_rtx_notify.notify_one();
                    return Ok(());
                }
                if self.conn.is_closed() {
                    return Err(TransportError::Closed);
                }
            }
        }

        // Legacy peer fallback (MEDIA_CAP_INPUT_BUNDLE_V1 not negotiated).
        if let Some(p) = pointer_state {
            let _ = self
                .send_fast_input(FastInputPacket {
                    op: FastInputOp::PointerMove as u8,
                    flags: 0,
                    aux: p.input_seq,
                    f0: p.x_norm,
                    f1: p.y_norm,
                    f2: 0.0,
                    f3: 0.0,
                    f4: 0.0,
                })
                .await;
        }
        match edge.payload {
            InputEdgePayload::PointerButton {
                button,
                down,
                use_current_pos,
                x_norm,
                y_norm,
            } => {
                self.send_control(&ControlMessage::Input(InputEvent::PointerButton {
                    x_norm,
                    y_norm,
                    button,
                    down,
                    use_current_pos,
                }))
                .await
            }
            InputEdgePayload::Key {
                mac_keycode,
                modifiers,
                down,
            } => {
                self.send_control(&ControlMessage::Input(InputEvent::Key {
                    mac_keycode,
                    modifiers,
                    down,
                }))
                .await
            }
            InputEdgePayload::Scroll {
                x_norm,
                y_norm,
                dx,
                dy,
                phase,
            } => {
                self.send_control(&ControlMessage::Input(InputEvent::Scroll {
                    x_norm,
                    y_norm,
                    dx,
                    dy,
                    phase,
                }))
                .await
            }
            InputEdgePayload::GamepadEdge {
                slot,
                buttons,
                lt,
                rt,
                neutral_reset,
            } => {
                let mut gp = gamepad_state
                    .filter(|s| s.slot == slot && !neutral_reset)
                    .map(|s| s.to_gamepad_state())
                    .unwrap_or(GamepadState {
                        slot,
                        ..Default::default()
                    });
                gp.slot = slot;
                gp.buttons = buttons;
                gp.lt = lt;
                gp.rt = rt;
                self.send_fast_input(gp.to_fast_packet(true)).await
            }
        }
    }

    /// Sends a `0x1C InputAckDatagram` (acknowledging applied `0x1B` edges and optionally
    /// piggybacking dual-motor gamepad rumble off Stream 0) when `MEDIA_CAP_INPUT_BUNDLE_V1` is
    /// negotiated; falls back to Stream-0 `ControlMessage::GamepadRumble` for legacy peers.
    pub async fn send_input_ack_or_rumble(
        &self,
        rumble: Option<InputAckRumble>,
    ) -> Result<(), TransportError> {
        if (self.peer_media_flags() & MEDIA_CAP_INPUT_BUNDLE_V1) != 0
            && self
                .conn
                .max_datagram_size()
                .is_some_and(|max| max >= InputAckDatagram::WIRE_LEN)
        {
            let ack = self
                .input_bundle_rx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .ack_snapshot(rumble);
            let mut wire = [0u8; InputAckDatagram::WIRE_LEN];
            ack.encode(&mut wire)?;
            return self.conn.send_datagram(Bytes::copy_from_slice(&wire));
        }
        if let Some(r) = rumble {
            return self
                .send_control(&ControlMessage::GamepadRumble {
                    slot: r.slot,
                    large_motor: r.low_freq,
                    small_motor: r.high_freq,
                    duration_ms: r.duration_ms,
                })
                .await;
        }
        Ok(())
    }

    /// Sends a fixed 24-byte `FastInputPacket`:
    /// - Idempotent high-rate `PointerMove` (absolute), cumulative `PointerDelta` carrying
    ///   `POINTER_DELTA_FLAG_CUMULATIVE` (zero-HOL loss-recovering relative mouse/trackpad motion),
    ///   steady-state `Stylus` motion, and steady-button analog `GamepadState` motion use
    ///   sequence-numbered QUIC unreliable datagrams (`0x15`) when supported by the peer, falling
    ///   back gracefully to the reliable `0x05` uni-stream when datagrams are disabled.
    /// - Legacy non-cumulative `PointerDelta`, stylus contact/button flag transitions, `Scroll`
    ///   events, `PointerButton (6)` / `Key (7)` (v3+, Stream-0 fallback on v0.8.6), and
    ///   `GamepadState` button-mask transitions or `GAMEPAD_FLAG_RELIABLE_EDGE` packets use the
    ///   reliable `0x05` uni-stream (with dual-path speculative `0x15` on ext_v4+ for gamepad).
    pub async fn send_fast_input(&self, mut pkt: FastInputPacket) -> Result<(), TransportError> {
        // Strict v3 gate: `v0.8.6` peers (`ext_version == 2`) do not understand `FastInputOp`
        // `PointerButton (6)` or `Key (7)` and drop unknown opcodes on `0x05`. Fall back cleanly
        // to Stream-0 `ControlMessage::Input` unless `peer_ext_version >= 3`.
        if matches!(
            pkt.op_kind(),
            Ok(FastInputOp::PointerButton | FastInputOp::Key)
        ) && !self.supports_fast_input_v3()
        {
            let ev = match pkt.op_kind() {
                Ok(FastInputOp::PointerButton) => pkt.decode_pointer_button(),
                Ok(FastInputOp::Key) => pkt.decode_key(),
                _ => None,
            };
            if let Some(ev) = ev {
                return self.send_control(&ControlMessage::Input(ev)).await;
            }
            return Ok(());
        }

        let use_datagram = match pkt.op_kind() {
            Ok(FastInputOp::PointerMove) => true,
            Ok(FastInputOp::PointerDelta) => (pkt.flags & POINTER_DELTA_FLAG_CUMULATIVE) != 0,
            Ok(FastInputOp::Stylus) => {
                let mut guard = self
                    .last_stylus_flags
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let steady_motion = *guard == Some(pkt.flags);
                *guard = Some(pkt.flags);
                steady_motion
            }
            Ok(FastInputOp::GamepadState) => {
                let slot = (pkt.flags & GAMEPAD_FLAG_SLOT_MASK) as usize;
                let force_reliable = (pkt.flags & GAMEPAD_FLAG_RELIABLE_EDGE) != 0;
                let sanitize = |v: f32| {
                    if v.is_finite() {
                        let c = v.clamp(-1.0, 1.0);
                        if c == 0.0 { 0.0 } else { c }
                    } else {
                        0.0
                    }
                };
                let lx = sanitize(pkt.f0);
                let ly = sanitize(pkt.f1);
                let rx = sanitize(pkt.f2);
                let ry = sanitize(pkt.f3);
                let (lt, rt) = unpack_gamepad_triggers(pkt.f4);
                let mut guard = self
                    .last_gamepad_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let (steady_analog, next_gen) = match guard[slot] {
                    None => (false, 1u8),
                    Some(prev) => {
                        let buttons_same = prev.buttons == pkt.aux;
                        let returned_to_zero = prev.analog_returned_to_zero(lx, ly, rx, ry, lt, rt);
                        if !force_reliable && buttons_same && !returned_to_zero {
                            (true, prev.gen_val)
                        } else {
                            (false, prev.gen_val.wrapping_add(1) & 0x0F)
                        }
                    }
                };
                guard[slot] = Some(LastGamepadWireState {
                    buttons: pkt.aux,
                    lx,
                    ly,
                    rx,
                    ry,
                    lt,
                    rt,
                    gen_val: next_gen,
                });
                pkt.flags = (pkt.flags & !GAMEPAD_FLAG_GEN_MASK) | encode_gamepad_gen(next_gen);
                steady_analog
            }
            Ok(FastInputOp::PointerButton | FastInputOp::Key) => false,
            _ => false,
        };
        let is_gamepad = matches!(pkt.op_kind(), Ok(FastInputOp::GamepadState));
        let is_pointer_delta = pkt.op == FastInputOp::PointerDelta as u8;
        let datagrams_supported = self
            .conn
            .max_datagram_size()
            .is_some_and(|max| max >= FastInputDatagram::WIRE_LEN);
        // Synchronously assign monotonic `0x15` seq + enqueue datagram so concurrent callers
        // can never invert `0x15` wire sequence numbers or have newer motion rejected as stale.
        let try_send_fast_dgram = |packet: FastInputPacket| -> bool {
            if !datagrams_supported
                || self.conn.datagram_send_buffer_space() < FastInputDatagram::WIRE_LEN
            {
                return false;
            }
            let mut seq_guard = self
                .fast_input_dgram_seq
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let seq = *seq_guard;
            let dg = FastInputDatagram { seq, packet };
            let mut wire = [0u8; FastInputDatagram::WIRE_LEN];
            dg.encode(&mut wire);
            if self
                .conn
                .send_datagram(Bytes::copy_from_slice(&wire))
                .is_ok()
            {
                *seq_guard = seq.wrapping_add(1);
                true
            } else {
                false
            }
        };

        if use_datagram {
            if try_send_fast_dgram(pkt) {
                if is_pointer_delta {
                    self.pointer_delta_dgram_sent
                        .fetch_add(1, Ordering::Relaxed);
                }
                return Ok(());
            }
            // When QUIC datagrams ARE supported on this connection, never spill an obsolete
            // steady-analog gamepad frame onto reliable `0x05` just because the datagram buffer
            // is momentarily full (a fresh sample arrives in ~4-8ms; spilling into `0x05` adds HOL).
            if is_gamepad && datagrams_supported {
                return Ok(());
            }
        } else if is_gamepad && datagrams_supported && self.supports_gamepad_dual_path_v4() {
            // Dual-path zero-HOL gamepad edge delivery (ext_v4+): fire a speculative `0x15`
            // datagram BEFORE awaiting the reliable `0x05` stream lock so button presses, trigger
            // pulls, and neutral releases arrive in 0.5 RTT even during 5G `0x05` stalls, while
            // the reliable `0x05` backup guarantees eventual delivery and receiver dedup drops the
            // duplicate without overwriting fresher analog stick motion.
            let _ = try_send_fast_dgram(pkt);
        }

        let mut wire = [0u8; FastInputPacket::WIRE_LEN];
        pkt.encode(&mut wire);
        let mut guard = self.fast_input_send.lock().await;
        if guard.is_none() {
            let mut uni = self.conn.open_uni().await?;
            uni.set_priority(i32::MAX);
            uni.write_all(&[UniStreamKind::FastInput as u8]).await?;
            *guard = Some(uni);
        }
        if let Some(stream) = guard.as_mut()
            && let Err(e) = stream.write_all(&wire).await
        {
            *guard = None;
            return Err(e);
        }
        if is_pointer_delta {
            self.pointer_delta_stream_sent
                .fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Receives the next 24-byte `FastInputPacket` from the concurrent uni-stream/datagram demuxer.
    ///
    /// Enforces cross-channel gamepad generation fencing via [`GamepadRxGenState`] so a delayed
    /// unreliable `0x15` non-zero stick datagram arriving after a newer reliable `0x05` release is
    /// strictly dropped while ext_v4 dual-path edges deduplicate cleanly, and resolves lossless
    /// gap-recovered `(dx, dy)` for cumulative `PointerDelta` datagrams.
    pub async fn recv_fast_input(&self) -> Result<FastInputPacket, TransportError> {
        let mut guard = self.fast_input_rx.lock().await;
        loop {
            let (mut pkt, via_reliable_stream) =
                guard.rx.recv().await.ok_or(TransportError::Closed)?;
            if matches!(pkt.op_kind(), Ok(FastInputOp::GamepadState))
                && let Some(pkt_gen) = decode_gamepad_gen(pkt.flags)
            {
                let slot = (pkt.flags & GAMEPAD_FLAG_SLOT_MASK) as usize;
                if !guard.gamepad_gen_state[slot].accept(pkt_gen, via_reliable_stream) {
                    continue;
                }
                pkt.flags &= !GAMEPAD_FLAG_GEN_MASK;
            } else if matches!(pkt.op_kind(), Ok(FastInputOp::PointerDelta)) {
                let Some((dx, dy)) = guard.pointer_delta_tracker.resolve(&pkt) else {
                    continue;
                };
                pkt.f0 = dx;
                pkt.f1 = dy;
            }
            return Ok(pkt);
        }
    }

    /// Sends a `CursorUpdateHeader` + optional PNG bitmap:
    /// - Position-only updates (`png.is_empty()`) use sequence-numbered QUIC unreliable datagrams
    ///   when supported by the peer (falling back gracefully to the reliable `0x06` uni-stream).
    /// - Cursor PNG shape updates (`!png.is_empty()`) ALWAYS travel over the reliable `0x06` uni-stream.
    pub async fn send_cursor_update(
        &self,
        mut hdr: CursorUpdateHeader,
        png: Bytes,
    ) -> Result<(), TransportError> {
        if png.len() > MAX_CURSOR_IMAGE_BYTES {
            return Err(TransportError::Protocol(
                vela_protocol::ProtocolError::MessageTooLarge(png.len()),
            ));
        }
        hdr.img_len = png.len() as u32;

        // Pure position-only motion (same visibility, in_bounds & shape_hash, changed coordinates,
        // no PNG) travels over sequence-numbered QUIC datagrams for zero HOL blocking. PNG shapes,
        // visibility/in_bounds/shape transitions, AND identical-coordinate settle anchors (emitted
        // once after pointer motion stops) travel over the reliable `0x06` uni-stream so dropped
        // tail `0x16` datagrams can never leave the client cursor stuck behind the host OS cursor.
        // Note: `input_echo_seq` is intentionally excluded from `next_state` so settle anchors
        // always stay reliable on `0x06`.
        let next_state = (
            hdr.visible,
            hdr.in_bounds || hdr.visible,
            hdr.shape_hash,
            hdr.x_norm.to_bits(),
            hdr.y_norm.to_bits(),
        );
        let (use_datagram, is_settle_anchor) = if png.is_empty() {
            let mut st = self
                .last_cursor_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let steady_motion =
                st.is_some_and(|(prev_vis, prev_in_bounds, prev_hash, prev_x, prev_y)| {
                    prev_vis == next_state.0
                        && prev_in_bounds == next_state.1
                        && prev_hash == next_state.2
                        && (prev_x != next_state.3 || prev_y != next_state.4)
                });
            let identical_settle =
                st.is_some_and(|(prev_vis, prev_in_bounds, prev_hash, prev_x, prev_y)| {
                    prev_vis == next_state.0
                        && prev_in_bounds == next_state.1
                        && prev_hash == next_state.2
                        && prev_x == next_state.3
                        && prev_y == next_state.4
                });
            *st = Some(next_state);
            (steady_motion, identical_settle && hdr.visible)
        } else {
            *self
                .last_cursor_state
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(next_state);
            (false, false)
        };

        if use_datagram
            && self
                .conn
                .max_datagram_size()
                .is_some_and(|max| max >= CursorPositionDatagram::WIRE_LEN)
            && self.conn.datagram_send_buffer_space() >= CursorPositionDatagram::WIRE_LEN
        {
            // Serialize sequence assignment + datagram enqueue synchronously so concurrent callers
            // never invert `0x16` cursor sequence numbers.
            let sent_via_dgram = {
                let mut seq_guard = self
                    .cursor_dgram_seq
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let seq = *seq_guard;
                let dg = CursorPositionDatagram { seq, header: hdr };
                let mut wire = [0u8; CursorPositionDatagram::WIRE_LEN];
                dg.encode(&mut wire);
                if self
                    .conn
                    .send_datagram(Bytes::copy_from_slice(&wire))
                    .is_ok()
                {
                    *seq_guard = seq.wrapping_add(1);
                    true
                } else {
                    false
                }
            };
            if sent_via_dgram {
                return Ok(());
            }
        }

        let mut buf = BytesMut::with_capacity(
            CursorUpdateHeader::WIRE_LEN + png.len() + CursorUpdateHeader::SPRITE_ECHO_TRAILER_LEN,
        );
        if is_settle_anchor {
            hdr.encode_settle(&mut buf);
        } else if !png.is_empty() && hdr.input_echo_seq != 0 && self.peer_media_flags() != 0 {
            hdr.encode_sprite_packet(&png, true, &mut buf)?;
        } else {
            hdr.encode(&mut buf);
            if !png.is_empty() {
                buf.extend_from_slice(&png);
            }
        }
        let mut guard = self.cursor_send.lock().await;
        if guard.is_none() {
            let mut uni = self.conn.open_uni().await?;
            uni.set_priority(i32::MAX);
            uni.write_all(&[UniStreamKind::CursorUpdate as u8]).await?;
            *guard = Some(uni);
        }
        if let Some(stream) = guard.as_mut()
            && let Err(e) = stream.write_all(&buf).await
        {
            *guard = None;
            return Err(e);
        }
        Ok(())
    }

    /// Explicitly sends a reliable `0x06` position-only settle anchor tagged with
    /// [`CursorUpdateHeader::META_FLAG_SETTLE`] so Wave 1B receivers accept it immediately via
    /// causal `input_echo_seq` checking even at `< 45ms` after the last `0x16` motion datagram.
    pub async fn send_cursor_settle(
        &self,
        mut hdr: CursorUpdateHeader,
    ) -> Result<(), TransportError> {
        hdr.img_len = 0;
        let next_state = (
            hdr.visible,
            hdr.in_bounds || hdr.visible,
            hdr.shape_hash,
            hdr.x_norm.to_bits(),
            hdr.y_norm.to_bits(),
        );
        *self
            .last_cursor_state
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(next_state);
        let mut buf = BytesMut::with_capacity(CursorUpdateHeader::WIRE_LEN);
        hdr.encode_settle(&mut buf);
        let mut guard = self.cursor_send.lock().await;
        if guard.is_none() {
            let mut uni = self.conn.open_uni().await?;
            uni.set_priority(i32::MAX);
            uni.write_all(&[UniStreamKind::CursorUpdate as u8]).await?;
            *guard = Some(uni);
        }
        if let Some(stream) = guard.as_mut()
            && let Err(e) = stream.write_all(&buf).await
        {
            *guard = None;
            return Err(e);
        }
        Ok(())
    }

    /// Receives the next cursor update `(CursorUpdateHeader, Bytes)` from the concurrent demuxer.
    pub async fn recv_cursor_update(&self) -> Result<(CursorUpdateHeader, Bytes), TransportError> {
        self.cursor_rx
            .lock()
            .await
            .recv()
            .await
            .ok_or(TransportError::Closed)
    }

    fn active_video_reorder_timeout(&self) -> Duration {
        let now_elapsed_ms = self.session_started_at.elapsed().as_millis() as u64;
        let last_shard_ms = self.rtc_last_shard_elapsed_ms.load(Ordering::Relaxed);
        let rtc_rx_active = last_shard_ms != session_tasks::RTC_LAST_SHARD_NONE
            && now_elapsed_ms.saturating_sub(last_shard_ms) < 2_000;
        if rtc_rx_active || self.rtc_active_mode.load(Ordering::Relaxed) {
            let jitter =
                Duration::from_micros(self.rtc_estimated_jitter_us.load(Ordering::Relaxed));
            compute_rtc_video_reorder_timeout(self.conn.rtt(), jitter)
        } else {
            compute_video_reorder_timeout(self.conn.rtt())
        }
    }

    /// Receives the next valid media frame (AudioFrame with strict priority even ahead of buffered
    /// video bursts, VideoFrame through `VideoReorderBuffer` with 0ms disposable-drop skip + dynamic
    /// RTT-scaled gap timeout `[80ms, 200ms]` for `StreamPerFrame` or `[120ms, 380ms]` for
    /// `vela-rtc` so 1-RTT NACK lands on 240ms WAN, or StillFrame) from the concurrent demuxer.
    pub async fn recv_media(&self) -> Result<ReceivedMedia, TransportError> {
        let mut rx_guard = self.media_rx.lock().await;
        let rx = &mut *rx_guard;

        // Strict audio priority fast-path: never let a buffered video burst starve queued 20ms audio.
        if rx.audio_open {
            match rx.audio_rx.try_recv() {
                Ok((header, payload)) => return Ok(ReceivedMedia::Audio { header, payload }),
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => rx.audio_open = false,
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {}
            }
        }

        let reorder_timeout = self.active_video_reorder_timeout();
        // Fast path: drain any already-buffered consecutive or timed-out video frame immediately.
        {
            let mut order = self.recv_video_order.lock().await;
            if let Some((header, payload)) = order
                .pop_ready()
                .or_else(|| order.pop_timed_out_with(Instant::now(), reorder_timeout))
            {
                self.latest_video_gop
                    .store(order.latest_gop, Ordering::Release);
                return Ok(ReceivedMedia::Video { header, payload });
            }
        }

        loop {
            let reorder_timeout = self.active_video_reorder_timeout();
            let gap_deadline = self
                .recv_video_order
                .lock()
                .await
                .next_gap_deadline_with(reorder_timeout);
            if !rx.audio_open && !rx.video_open && !rx.still_open {
                // Flush any remaining buffered video frame before reporting Closed.
                let flush_timeout = reorder_timeout.max(RTC_VIDEO_REORDER_TIMEOUT_MAX);
                if let Some((header, payload)) = self
                    .recv_video_order
                    .lock()
                    .await
                    .pop_timed_out_with(Instant::now() + flush_timeout, flush_timeout)
                {
                    return Ok(ReceivedMedia::Video { header, payload });
                }
                return Err(TransportError::Closed);
            }
            tokio::select! {
                biased;
                res = rx.audio_rx.recv(), if rx.audio_open => {
                    match res {
                        Some((header, payload)) => {
                            return Ok(ReceivedMedia::Audio { header, payload });
                        }
                        None => rx.audio_open = false,
                    }
                }
                res = rx.disposable_skip_rx.recv(), if rx.disposable_skip_open => {
                    match res {
                        Some((gop_id, frame_id)) => {
                            let mut order = self.recv_video_order.lock().await;
                            if order.mark_disposable_dropped(gop_id, frame_id) {
                                let mut ids = self
                                    .skipped_disposable_ids
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                if ids.len() == MAX_SKIPPED_DISPOSABLE_IDS {
                                    ids.pop_front();
                                }
                                ids.push_back((gop_id, frame_id));
                            }
                            if let Some((ready_hdr, ready_payload)) = order.pop_ready() {
                                self.latest_video_gop
                                    .store(order.latest_gop, Ordering::Release);
                                return Ok(ReceivedMedia::Video {
                                    header: ready_hdr,
                                    payload: ready_payload,
                                });
                            }
                        }
                        None => rx.disposable_skip_open = false,
                    }
                }
                res = rx.video_rx.recv(), if rx.video_open => {
                    match res {
                        Some((header, payload)) => {
                            let mut order = self.recv_video_order.lock().await;
                            if !order.should_accept_header(&header) {
                                continue;
                            }
                            let ready = order.push_at(Instant::now(), header, payload);
                            self.latest_video_gop
                                .store(order.latest_gop, Ordering::Release);
                            if let Some((ready_hdr, ready_payload)) = ready {
                                return Ok(ReceivedMedia::Video {
                                    header: ready_hdr,
                                    payload: ready_payload,
                                });
                            }
                        }
                        None => rx.video_open = false,
                    }
                }
                _ = async {
                    if let Some(deadline) = gap_deadline {
                        tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                }, if gap_deadline.is_some() => {
                    let mut order = self.recv_video_order.lock().await;
                    if let Some((ready_hdr, ready_payload)) =
                        order.pop_timed_out_with(Instant::now(), reorder_timeout)
                    {
                        self.latest_video_gop
                            .store(order.latest_gop, Ordering::Release);
                        return Ok(ReceivedMedia::Video {
                            header: ready_hdr,
                            payload: ready_payload,
                        });
                    }
                }
                res = rx.still_rx.recv(), if rx.still_open => {
                    match res {
                        Some((header, payload)) => {
                            return Ok(ReceivedMedia::Still { header, payload });
                        }
                        None => rx.still_open = false,
                    }
                }
            }
        }
    }
}

const STILL_FRAME_PRIORITY: i32 = -(i32::MAX / 2);
const VIDEO_PRIORITY_MIN: i32 = STILL_FRAME_PRIORITY + 1;
const VIDEO_PRIORITY_MAX: i32 = i32::MAX - 16;
const VIDEO_PRIORITY_FRAME_SLOTS: u32 = 16_384; // 1 << 14 (>2.2 min @ 120fps per GOP)
const VIDEO_PRIORITY_MAX_GOP_SLOT: u64 = ((VIDEO_PRIORITY_MAX as i64
    - VIDEO_PRIORITY_MIN as i64
    - (VIDEO_PRIORITY_FRAME_SLOTS as i64 - 1))
    / VIDEO_PRIORITY_FRAME_SLOTS as i64) as u64;

/// Computes the QUIC unidirectional stream priority for a `StreamPerFrame` video frame.
///
/// Guarantees:
/// - Strictly above `StillFrame` / `BinaryAsset` (`-(i32::MAX / 2)`) and `FileTransfer` (`i32::MIN + 1`).
/// - Strictly below `RtcCapabilities` (`i32::MAX - 2`), Control (`i32::MAX - 1`), and Audio/Input/Cursor (`i32::MAX`).
/// - Newer GOP epochs strictly outrank draining prior-GOP IDRs (`(g + 1, f) > (g, 0)`).
/// - Within a single GOP epoch, priority strictly decreases with `relative_frame_id` (`(g, f) > (g, f + 1)`).
pub(crate) fn compute_video_stream_priority(gop_rank: u64, relative_frame_id: u32) -> i32 {
    let gop_slot = gop_rank.min(VIDEO_PRIORITY_MAX_GOP_SLOT) as i64;
    let inv_frame = (VIDEO_PRIORITY_FRAME_SLOTS - 1)
        .saturating_sub(relative_frame_id.min(VIDEO_PRIORITY_FRAME_SLOTS - 1))
        as i64;
    let raw =
        VIDEO_PRIORITY_MIN as i64 + gop_slot * (VIDEO_PRIORITY_FRAME_SLOTS as i64) + inv_frame;
    raw.clamp(VIDEO_PRIORITY_MIN as i64, VIDEO_PRIORITY_MAX as i64) as i32
}

/// Returns `true` when `send_video_frame` should defer `AutoPreferRtcOnWan` frame-#1 WAN
/// cold-start routing because `conn.rtt()` is still the unmeasured synthetic `QUIC_INITIAL_RTT`
/// (50ms placeholder before the first real ACK sample arrives on a non-USB path).
pub(crate) fn should_defer_wan_cold_start_on_unmeasured_rtt(
    raw_rtt: Duration,
    is_via_usb_bridge: bool,
    policy: rtc::RtcRoutingPolicy,
    current_mode: rtc::VideoTransportMode,
) -> bool {
    !is_via_usb_bridge
        && raw_rtt == QUIC_INITIAL_RTT
        && policy == rtc::RtcRoutingPolicy::AutoPreferRtcOnWan
        && current_mode == rtc::VideoTransportMode::StreamPerFrame
}

/// Pure predicate for proactive downlink `1x` audio RED floor (`0.005`) on WAN `VelaRtc` paths:
/// - Zero overhead (`0.0`) on clean LAN/USB (`rtt < 15ms` or `StreamPerFrame`) and client uplink.
/// - Active during `Startup` or active micro-probing on WAN (`rtt >= 15ms`) and during `Cruise` on
///   elevated-RTT (`>= 25ms`) or jittery (`rtt >= 15ms && jitter >= 6ms`) WAN paths when
///   `wire_budget >= 2500k`.
pub(crate) fn compute_proactive_wan_audio_red_loss(
    is_client_uplink: bool,
    mode: rtc::VideoTransportMode,
    rtt: Duration,
    rtt_jitter_ewma_ms: f64,
    phase: rtc::gcc::BbrPhase,
    is_probing: bool,
    wire_budget_kbps: u32,
) -> f64 {
    if is_client_uplink
        || mode != rtc::VideoTransportMode::VelaRtc
        || rtt < Duration::from_millis(15)
    {
        return 0.0;
    }
    let wan_audio_jitter_or_rtt = rtt >= Duration::from_millis(25)
        || (rtt >= Duration::from_millis(15) && rtt_jitter_ewma_ms >= 6.0);
    if phase == rtc::gcc::BbrPhase::Startup
        || is_probing
        || (wan_audio_jitter_or_rtt && wire_budget_kbps >= 2_500)
    {
        0.005
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use vela_protocol::{VIDEO_FLAG_DISPOSABLE, VIDEO_FLAG_KEYFRAME, VideoCodec};

    #[tokio::test]
    async fn recv_media_bounds_unclaimed_disposable_resets_without_skipping_references() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let server = VelaServer::bind((Ipv4Addr::LOCALHOST, 0).into(), None).unwrap();
            let connect = async {
                let (client, _, _) = connect_race(
                    &[server.local_addr().unwrap()],
                    Some(&server.fingerprint_hex()),
                    Duration::from_secs(3),
                )
                .await
                .unwrap();
                client
                    .send_control(&ControlMessage::Ping { ts_us: 1 })
                    .await
                    .unwrap();
                client
            };
            let (sender, client) = tokio::join!(server.accept(), connect);
            let sender = sender.unwrap();
            let header = |gop_id, frame_id, flags| VideoFrameHeader {
                gop_id,
                frame_id,
                flags,
                pts_us: u64::from(frame_id) * 8_333,
                width: 1280,
                height: 720,
                codec: VideoCodec::Hevc,
            };
            let partial = async |gop, id| {
                let mut stream = sender.conn.open_uni().await.unwrap();
                let mut head = BytesMut::new();
                header(gop, id, VIDEO_FLAG_DISPOSABLE).encode(&mut head);
                stream.write_all(&head).await.unwrap();
                stream
            };
            let receive = async |gop, id| {
                let expected = header(gop, id, if id == 0 { VIDEO_FLAG_KEYFRAME } else { 0 });
                sender
                    .send_video_frame(expected, Bytes::from_static(b"video"))
                    .await
                    .unwrap();
                let ReceivedMedia::Video { header, .. } = client.recv_media().await.unwrap() else {
                    panic!("expected video");
                };
                assert_eq!(header, expected);
            };

            for id in (0..520).step_by(2) {
                let mut stream = partial(1, id + 1).await;
                receive(1, id).await;
                if id == 2 {
                    assert_eq!(client.take_skipped_disposable_frames(), [(1, 1)]);
                    assert!(client.take_skipped_disposable_frames().is_empty());
                }
                stream.reset(1);
            }
            let mut stale = partial(1, 521).await;
            receive(1, 520).await;
            let skips = client.take_skipped_disposable_frames();
            assert_eq!(skips.len(), 128);
            assert!(
                skips
                    .into_iter()
                    .eq((265..520).step_by(2).map(|id| (1, id)))
            );

            let mut next = partial(2, 1).await;
            receive(2, 0).await;
            stale.reset(1);
            next.reset(1);
            while client.media_rx.lock().await.disposable_skip_rx.len() < 2 {
                tokio::task::yield_now().await;
            }
            receive(2, 2).await;
            assert_eq!(client.take_skipped_disposable_frames(), [(2, 1)]);
        })
        .await
        .expect("QUIC reset sequence must complete");
    }

    #[tokio::test]
    async fn file_receiver_cancellation_removes_incomplete_part() {
        check_interrupted_receive(true).await;
    }

    #[tokio::test]
    async fn file_receiver_failed_ack_removes_complete_part() {
        check_interrupted_receive(false).await;
    }

    async fn check_interrupted_receive(cancel: bool) {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let dst = std::env::temp_dir().join(format!(
            "vela_part_cancel_{}_{}",
            std::process::id(),
            TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dst).unwrap();
        let dest = dst.clone();
        let receiver = tokio::spawn(async move {
            let session = server.accept().await.unwrap();
            session.recv_control().await.unwrap();
            session.accept_file_stream(&dest).await
        });
        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        let (mut send, mut ack) = client.conn.open_bi().await.unwrap();
        if !cancel {
            ack.stop(1);
        }
        let mut head = BytesMut::new();
        FileStreamHeader {
            transfer_id: 7,
            size_bytes: 2,
        }
        .encode(&mut head);
        head.extend_from_slice(b"x");
        send.write_all(&head).await.unwrap();

        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if std::fs::read_dir(&dst)
                    .unwrap()
                    .flatten()
                    .any(|p| std::fs::read(p.path()).unwrap() == b"x")
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        if cancel {
            receiver.abort();
            assert!(receiver.await.unwrap_err().is_cancelled());
        } else {
            send.write_all(b"y").await.unwrap();
            send.finish();
            let failure = receiver.await.unwrap().unwrap_err();
            assert!(matches!(failure, TransportError::Write(_)), "{failure}");
        }
        let remaining = std::fs::read_dir(&dst).unwrap().count();
        std::fs::remove_dir_all(dst).unwrap();
        assert_eq!(remaining, 0, "interrupted transfer left a staging file");
    }

    #[cfg(target_vendor = "apple")]
    #[tokio::test]
    async fn ipv4_loopback_client_owns_reply_port_across_rebind() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let mapped = SocketAddr::from((Ipv4Addr::LOCALHOST.to_ipv6_mapped(), addr.port()));

        for target in [addr, mapped] {
            let ((client, connected), peer) = tokio::join!(
                async {
                    let (client, connected, _) =
                        connect_race(&[target], Some(&fp), Duration::from_secs(3))
                            .await
                            .unwrap();
                    client
                        .send_control(&ControlMessage::Ping { ts_us: 1 })
                        .await
                        .unwrap();
                    (client, connected)
                },
                tokio::time::timeout(Duration::from_secs(5), server.accept())
            );
            assert_eq!(connected, target);
            let peer = peer.unwrap().unwrap();
            let QuicConn::Direct {
                client_endpoint: Some(endpoint),
                ..
            } = &client.conn
            else {
                panic!("expected a direct QUIC client");
            };
            let original_port = endpoint.local_addr().unwrap().port();
            for ts_us in [1, 2] {
                let ping = ControlMessage::Ping { ts_us };
                if ts_us == 2 {
                    client.rebind_network().await.unwrap();
                    assert_ne!(endpoint.local_addr().unwrap().port(), original_port);
                    client.send_control(&ping).await.unwrap();
                }
                assert_eq!(
                    tokio::time::timeout(Duration::from_secs(2), peer.recv_control())
                        .await
                        .unwrap()
                        .unwrap(),
                    ping
                );
                let local = endpoint.local_addr().unwrap();
                assert!(
                    local.is_ipv4(),
                    "{target} must reserve its IPv4 reply port, got {local}"
                );
                assert_eq!(peer.remote_address().port(), local.port());
                peer.send_control(&ping).await.unwrap();
                assert_eq!(
                    tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                        .await
                        .unwrap()
                        .unwrap(),
                    ping
                );
            }
            client.close();
            peer.close();
        }
        server.close();
    }

    #[test]
    fn proactive_wan_audio_red_protects_wan_cruise_without_lan_or_low_bw_tax() {
        use rtc::VideoTransportMode::{StreamPerFrame, VelaRtc};
        use rtc::gcc::BbrPhase::{Cruise, Startup};

        // Clean LAN/USB & StreamPerFrame: strictly 0.0 overhead.
        assert_eq!(
            compute_proactive_wan_audio_red_loss(
                false,
                StreamPerFrame,
                Duration::from_millis(30),
                10.0,
                Cruise,
                false,
                10_000
            ),
            0.0
        );
        assert_eq!(
            compute_proactive_wan_audio_red_loss(
                false,
                VelaRtc,
                Duration::from_millis(3),
                1.0,
                Cruise,
                false,
                20_000
            ),
            0.0
        );
        // Client uplink never activates downlink proactive RED.
        assert_eq!(
            compute_proactive_wan_audio_red_loss(
                true,
                VelaRtc,
                Duration::from_millis(35),
                10.0,
                Cruise,
                false,
                10_000
            ),
            0.0
        );
        // WAN Cruise >= 25ms RTT or >= 15ms RTT + >= 6ms jitter with >= 2.5 Mbps budget -> 0.005 (1x RED).
        assert_eq!(
            compute_proactive_wan_audio_red_loss(
                false,
                VelaRtc,
                Duration::from_millis(28),
                2.0,
                Cruise,
                false,
                4_000
            ),
            0.005
        );
        assert_eq!(
            compute_proactive_wan_audio_red_loss(
                false,
                VelaRtc,
                Duration::from_millis(18),
                7.5,
                Cruise,
                false,
                4_000
            ),
            0.005
        );
        // Low-jitter 18ms WAN Cruise stays 0.0; starved < 2.5 Mbps WAN Cruise stays 0.0.
        assert_eq!(
            compute_proactive_wan_audio_red_loss(
                false,
                VelaRtc,
                Duration::from_millis(18),
                2.0,
                Cruise,
                false,
                4_000
            ),
            0.0
        );
        assert_eq!(
            compute_proactive_wan_audio_red_loss(
                false,
                VelaRtc,
                Duration::from_millis(35),
                10.0,
                Cruise,
                false,
                1_800
            ),
            0.0
        );
        // Startup or active micro-probing on WAN >= 15ms remains protected regardless of budget.
        assert_eq!(
            compute_proactive_wan_audio_red_loss(
                false,
                VelaRtc,
                Duration::from_millis(18),
                1.0,
                Startup,
                false,
                2_000
            ),
            0.005
        );
        assert_eq!(
            compute_proactive_wan_audio_red_loss(
                false,
                VelaRtc,
                Duration::from_millis(18),
                1.0,
                Cruise,
                true,
                2_000
            ),
            0.005
        );
    }

    #[test]
    fn exam_rc7_synthetic_quic_initial_rtt_does_not_false_flap_lan_to_vela_rtc() {
        use rtc::{RtcRoutingPolicy, RtcSenderEngine, VideoTransportMode};

        // Unmeasured synthetic `QUIC_INITIAL_RTT` (50ms) on non-USB `AutoPreferRtcOnWan` in
        // `StreamPerFrame` MUST defer cold-start switch until a real RTT sample arrives.
        assert!(should_defer_wan_cold_start_on_unmeasured_rtt(
            QUIC_INITIAL_RTT,
            false,
            RtcRoutingPolicy::AutoPreferRtcOnWan,
            VideoTransportMode::StreamPerFrame,
        ));
        // USB bridge (already mapped to 1ms), explicit policies, already-active VelaRtc, and any
        // real measured RTT (even 15ms, 35ms, 49ms, 51ms, 150ms) MUST NOT be deferred.
        assert!(!should_defer_wan_cold_start_on_unmeasured_rtt(
            QUIC_INITIAL_RTT,
            true,
            RtcRoutingPolicy::AutoPreferRtcOnWan,
            VideoTransportMode::StreamPerFrame,
        ));
        assert!(!should_defer_wan_cold_start_on_unmeasured_rtt(
            QUIC_INITIAL_RTT,
            false,
            RtcRoutingPolicy::ForceRtcIfNegotiated,
            VideoTransportMode::StreamPerFrame,
        ));
        assert!(!should_defer_wan_cold_start_on_unmeasured_rtt(
            QUIC_INITIAL_RTT,
            false,
            RtcRoutingPolicy::AutoPreferRtcOnWan,
            VideoTransportMode::VelaRtc,
        ));
        for measured_ms in [2u64, 15, 35, 49, 51, 150] {
            assert!(!should_defer_wan_cold_start_on_unmeasured_rtt(
                Duration::from_millis(measured_ms),
                false,
                RtcRoutingPolicy::AutoPreferRtcOnWan,
                VideoTransportMode::StreamPerFrame,
            ));
        }

        // End-to-end router check: deferring frame #1 on synthetic 50ms followed by a real 2ms LAN
        // sample keeps `StreamPerFrame` with 0 mode switches, while a real 30ms WAN sample enters
        // `VelaRtc` cleanly on the very first measured sample.
        let t0 = Instant::now();
        let mut lan_sender =
            RtcSenderEngine::new(35_000, 50_000, 60, RtcRoutingPolicy::AutoPreferRtcOnWan, t0);
        lan_sender.set_peer_capabilities(1, 1080, 0x03, true);
        if !should_defer_wan_cold_start_on_unmeasured_rtt(
            QUIC_INITIAL_RTT,
            false,
            lan_sender.router().policy(),
            lan_sender.video_transport_mode(),
        ) {
            lan_sender.evaluate_mode_with_seed(t0, QUIC_INITIAL_RTT, 0.0, Some(1150), None);
        }
        assert_eq!(
            lan_sender.video_transport_mode(),
            VideoTransportMode::StreamPerFrame
        );
        let mode_after_ack = lan_sender.evaluate_mode_with_seed(
            t0 + Duration::from_millis(16),
            Duration::from_millis(2),
            0.0,
            Some(1150),
            None,
        );
        assert_eq!(mode_after_ack, VideoTransportMode::StreamPerFrame);
        assert_eq!(lan_sender.telemetry().mode_switches, 0);

        let mut wan_sender =
            RtcSenderEngine::new(8_000, 50_000, 60, RtcRoutingPolicy::AutoPreferRtcOnWan, t0);
        wan_sender.set_peer_capabilities(1, 1080, 0x03, true);
        let wan_mode = wan_sender.evaluate_mode_with_seed(
            t0 + Duration::from_millis(16),
            Duration::from_millis(30),
            0.0,
            Some(1150),
            None,
        );
        assert_eq!(wan_mode, VideoTransportMode::VelaRtc);
    }

    #[tokio::test]
    async fn exam_rc7_atomic_reorder_timeout_never_locks_rtc_receiver_mutex() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let server = VelaServer::bind((Ipv4Addr::LOCALHOST, 0).into(), None).unwrap();
            let addr = server.local_addr().unwrap();
            let fp = server.fingerprint_hex();
            let connect = async {
                let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                    .await
                    .unwrap();
                client
                    .send_control(&ControlMessage::Ping { ts_us: 1 })
                    .await
                    .unwrap();
                client
            };
            let (sender, client) = tokio::join!(server.accept(), connect);
            let sender = sender.unwrap();

            // Hold BOTH `rtc_receiver` (simulating active RS `fec::decode_block` on another OS
            // thread) AND `rtc_sender` mutexes while exercising `active_video_reorder_timeout()`
            // AND a live `recv_media().await` frame delivery!
            let rx_mutex = client.rtc_receiver.clone();
            let tx_mutex = client.rtc_sender.clone();
            let (locked_tx, locked_rx) = std::sync::mpsc::channel::<()>();
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let lock_holder = std::thread::spawn(move || {
                let _rx_guard = rx_mutex.lock().unwrap();
                let _tx_guard = tx_mutex.lock().unwrap();
                let _ = locked_tx.send(());
                let _ = release_rx.recv();
            });
            locked_rx.recv().unwrap();

            // 1. Clean LAN (`RTC_LAST_SHARD_NONE`, `rtc_active_mode = false`): StreamPerFrame timeout.
            assert_eq!(
                client.active_video_reorder_timeout(),
                compute_video_reorder_timeout(client.conn.rtt())
            );

            // 2. Active `vela-rtc` shard arrival + published jitter: lock-free RTC timeout!
            let now_ms = client.session_started_at.elapsed().as_millis() as u64;
            client
                .rtc_last_shard_elapsed_ms
                .store(now_ms, Ordering::Relaxed);
            client
                .rtc_estimated_jitter_us
                .store(80_000, Ordering::Relaxed);
            assert_eq!(
                client.active_video_reorder_timeout(),
                compute_rtc_video_reorder_timeout(client.conn.rtt(), Duration::from_millis(80))
            );

            // 3. Live `recv_media().await` completes immediately without touching `rtc_receiver`!
            let hdr = VideoFrameHeader {
                gop_id: 1,
                frame_id: 0,
                pts_us: 16_666,
                width: 1280,
                height: 720,
                codec: VideoCodec::Hevc,
                flags: VIDEO_FLAG_KEYFRAME,
            };
            sender
                .send_video_frame(hdr, Bytes::from_static(b"lock-free-media"))
                .await
                .unwrap();
            match client.recv_media().await.unwrap() {
                ReceivedMedia::Video { header, payload } => {
                    assert_eq!(header, hdr);
                    assert_eq!(&payload[..], b"lock-free-media");
                }
                other => panic!("expected Video while rtc_receiver locked, got {other:?}"),
            }

            let _ = release_tx.send(());
            lock_holder.join().unwrap();
            client.close();
            server.close();
        })
        .await
        .expect("atomic reorder timeout and recv_media must never contend on rtc_receiver mutex");
    }

    #[test]
    fn exam_rc7_stream_per_frame_newer_gop_idr_outranks_draining_prior_gop_idr() {
        // 1. Strict ordering across GOP epochs and within each GOP.
        let gop1_idr = compute_video_stream_priority(1, 0);
        let gop1_p1 = compute_video_stream_priority(1, 1);
        let gop1_p3600 = compute_video_stream_priority(1, 3_600);
        let gop2_idr = compute_video_stream_priority(2, 0);
        let gop2_p1 = compute_video_stream_priority(2, 1);
        let gop2_p3600 = compute_video_stream_priority(2, 3_600);

        assert!(
            gop2_idr > gop1_idr,
            "newer recovery GOP IDR ({gop2_idr}) must strictly outrank draining prior-GOP IDR ({gop1_idr})"
        );
        assert!(
            gop2_p1 > gop1_idr && gop2_p3600 > gop1_idr,
            "active recovery GOP frames must strictly outrank draining prior-GOP IDR"
        );
        assert!(gop1_idr > gop1_p1 && gop1_p1 > gop1_p3600);
        assert!(gop2_idr > gop2_p1 && gop2_p1 > gop2_p3600);

        // 2. Priority band bounds: strictly above StillFrame/BinaryAsset, strictly below Control/RtcCaps.
        let min_video = compute_video_stream_priority(0, u32::MAX);
        let max_video = compute_video_stream_priority(u64::MAX, 0);
        assert!(
            min_video > STILL_FRAME_PRIORITY,
            "lowest video priority ({min_video}) must stay strictly above StillFrame ({STILL_FRAME_PRIORITY})"
        );
        assert!(
            max_video < i32::MAX - 2,
            "highest video priority ({max_video}) must stay strictly below RtcCapabilities"
        );

        // 3. Even with globally monotonic non-zero `frame_id`s across GOPs, `SendVideoState`
        //    anchors `active_gop_base_frame_id` so GOP 2 IDR (frame_id=180) outranks GOP 1 IDR
        //    (frame_id=0) and GOP 2 P-frame (frame_id=181) ranks strictly below GOP 2 IDR.
        let mut state = SendVideoState::default();
        let t0 = Instant::now();
        let rtt = Duration::from_millis(2);
        let mk = |gop_id, frame_id, flags| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: u64::from(frame_id) * 16_666,
            width: 2560,
            height: 1440,
            codec: VideoCodec::Hevc,
            flags,
        };
        let (ep1, _) = state
            .prepare_frame(&mk(1, 0, VIDEO_FLAG_KEYFRAME), t0, rtt)
            .unwrap();
        let p_g1_idr =
            compute_video_stream_priority(ep1, 0u32.saturating_sub(state.active_gop_base_frame_id));
        let (ep2, _) = state
            .prepare_frame(
                &mk(2, 180, VIDEO_FLAG_KEYFRAME),
                t0 + Duration::from_millis(50),
                rtt,
            )
            .unwrap();
        let p_g2_idr = compute_video_stream_priority(
            ep2,
            180u32.saturating_sub(state.active_gop_base_frame_id),
        );
        let (ep2_p, _) = state
            .prepare_frame(&mk(2, 181, 0), t0 + Duration::from_millis(66), rtt)
            .unwrap();
        let p_g2_p1 = compute_video_stream_priority(
            ep2_p,
            181u32.saturating_sub(state.active_gop_base_frame_id),
        );
        assert!(p_g2_idr > p_g1_idr);
        assert!(p_g2_idr > p_g2_p1);
        assert!(p_g2_p1 > p_g1_idr);
    }

    #[tokio::test]
    async fn subscribe_abr_action_pushes_immediately_on_0x18_feedback_without_poll_lag() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let server = VelaServer::bind((Ipv4Addr::LOCALHOST, 0).into(), None).unwrap();
            let addr = server.local_addr().unwrap();
            let fp = server.fingerprint_hex();
            let connect = async {
                let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                    .await
                    .unwrap();
                client
                    .send_control(&ControlMessage::Ping { ts_us: 1 })
                    .await
                    .unwrap();
                client
            };
            let (sender, client) = tokio::join!(server.accept(), connect);
            let sender = sender.unwrap();
            let _ = sender.recv_control().await.unwrap();

            // Put sender into active VelaRtc mode so `0x18 VideoFeedbackDatagram` drives GCC ABR.
            sender.set_peer_rtc_capabilities(
                RTC_PROTOCOL_VERSION,
                RTC_MAX_DATAGRAM_BYTES as u16,
                RTC_FEC_XOR | RTC_FEC_RS_GF256,
                true,
            );
            sender.set_rtc_routing_policy(rtc::RtcRoutingPolicy::ForceRtcIfNegotiated);
            sender.seed_abr_rate(18_000, 60);
            let idr = VideoFrameHeader {
                gop_id: 1,
                frame_id: 0,
                pts_us: 0,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: VIDEO_FLAG_KEYFRAME,
            };
            let _ = sender
                .send_video_frame(idr, Bytes::from(vec![0x5Au8; 4_096]))
                .await
                .unwrap();
            assert_eq!(sender.video_transport_mode(), rtc::VideoTransportMode::VelaRtc);

            // Subscribe AFTER entering VelaRtc and verify initial snapshot matches authoritative state.
            let mut abr_rx = sender.subscribe_abr_action();
            let initial = *abr_rx.borrow();
            assert_eq!(initial, sender.current_abr_action());

            // 1. Seed transition wakes subscriber immediately (0ms).
            sender.seed_abr_rate(16_000, 60);
            tokio::time::timeout(Duration::from_millis(50), abr_rx.changed())
                .await
                .expect("seed_abr_rate must notify subscriber immediately")
                .expect("watch channel must stay open");
            let seeded = *abr_rx.borrow_and_update();
            assert_eq!(seeded, sender.current_abr_action());
            assert_ne!(seeded, initial);

            // 2. Real wire `0x18` feedback datagram with severe loss wakes subscriber immediately
            //    (well under the legacy 250ms poll interval) with GCC's reduced bitrate action.
            let fb = vela_protocol::VideoFeedbackDatagram {
                flags: 0,
                feedback_seq: 1,
                echo_send_ts_us: 10_000,
                hold_time_us: 0,
                highest_decoded_gop_id: 1,
                highest_decoded_frame_id: 0,
                pli_gop_id: 0,
                loss_rate_q16: vela_protocol::VideoFeedbackDatagram::quantize_loss_rate(0.25),
                twcc_samples: Vec::new(),
                nack_entries: Vec::new(),
                rx_counters_v2: None,
            };
            let mut wire = BytesMut::new();
            fb.encode(&mut wire).unwrap();

            let sent_at = Instant::now();
            client.conn.send_datagram(wire.freeze()).unwrap();
            tokio::time::timeout(Duration::from_millis(120), abr_rx.changed())
                .await
                .expect("0x18 feedback must push AbrAction immediately without 250ms poll lag")
                .expect("watch channel must stay open");
            let elapsed = sent_at.elapsed();
            let after_fb = *abr_rx.borrow_and_update();
            assert!(
                after_fb.target_bitrate_kbps < seeded.target_bitrate_kbps,
                "25% loss 0x18 feedback must cut target bitrate: before={seeded:?} after={after_fb:?}"
            );
            assert_eq!(after_fb, sender.current_abr_action());
            assert!(
                elapsed < Duration::from_millis(120),
                "0x18 ABR push latency {elapsed:?} exceeded immediate bound"
            );

            // 3. Re-applying an identical action must NOT spuriously wake the subscriber.
            let cur = sender.current_abr_action();
            sender.set_audio_bitrate_kbps(sender.audio_bitrate_kbps());
            assert_eq!(sender.current_abr_action(), cur);
            assert!(
                tokio::time::timeout(Duration::from_millis(25), abr_rx.changed())
                    .await
                    .is_err(),
                "unchanged AbrAction must not spuriously trigger send_if_modified"
            );

            client.close();
            sender.close();
            server.close();
        })
        .await
        .expect("event-driven ABR subscription test must complete cleanly");
    }
}
