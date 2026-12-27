//! QUIC Stream-per-Frame transport with:
//! - QUIC RFC 9000 1200B minimum UDP payload floor with PMTUD disabled (prevents probing >1200B over 1280B IPv6/VPN paths)
//! - TLS 1.3 certificate SHA-256 fingerprint pinning (with TOFU first-pair support)
//! - Happy Eyeballs concurrent LAN / Tailscale / pure-Rust `iroh` P2P endpoint racing
//! - GOP-epoch fenced Stream-per-Frame video sender/receiver (zero broken reference chains)
//! - RTT-gradient adaptive bitrate controller (ABR)

pub mod abr;
pub mod p2p;
pub mod rate_control;
pub mod rtc;
pub mod tls;
mod unlock;
pub mod usb_bridge;

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use quinn::{Endpoint, EndpointConfig, IdleTimeout, TransportConfig};
use sha2::{Digest, Sha256};
use socket2::{Domain, Protocol, Socket, Type};
use thiserror::Error;
use tokio::sync::{Mutex, Notify, mpsc, watch};
use vela_protocol::{
    AUDIO_DGRAM_FLAG_FRAME_10MS, AssetFrameHeader, AudioCodec, AudioFrameDatagram,
    AudioFrameHeader, BIDI_STREAM_FILE_TRANSFER, ControlMessage, CursorPositionDatagram,
    CursorUpdateHeader, DatagramKind, FastInputDatagram, FastInputOp, FastInputPacket,
    FileStreamHeader, GAMEPAD_FLAG_GEN_MASK, GAMEPAD_FLAG_RELIABLE_EDGE, GAMEPAD_FLAG_SLOT_MASK,
    GAMEPAD_MAX_SLOTS, MAX_CONTROL_MSG_BYTES, POINTER_DELTA_FLAG_CUMULATIVE,
    PROTOCOL_EXTENSION_VERSION_V3, PROTOCOL_EXTENSION_VERSION_V4, PointerDeltaCumTracker,
    QUIC_RFC9000_MIN_UDP_PAYLOAD, RTC_FEC_RS_GF256, RTC_FEC_XOR, RTC_MAX_DATAGRAM_BYTES,
    RTC_PROTOCOL_VERSION, RtcCapabilitiesHeader, StillFrameHeader, UniStreamKind,
    VideoFeedbackDatagram, VideoFrameHeader, decode_control, decode_gamepad_gen, encode_control,
    encode_gamepad_gen, unpack_gamepad_triggers,
};

pub use abr::{
    ABR_DEFAULT_MAX_FPS, ABR_DEFAULT_MAX_KBPS, AbrAction, AbrController, TransportStatsSample,
};
pub use p2p::VELA_P2P_ALPN;
pub use rate_control::{
    DIRECT_MEASURED_LAN_MAX_RTT, InitialVideoCapabilities, InitialVideoPolicy, PathIdentity,
    PathSwitchHysteresis, SAME_ENDPOINT_LAN_PROMOTE_POLLS, SAME_ENDPOINT_WAN_DEMOTE_MIN_RTT,
    SAME_ENDPOINT_WAN_DEMOTE_POLLS, STARTUP_AUDIO_RESERVE_KBPS, STARTUP_GOOD_WAN_MAX_RTT,
    STARTUP_HIGH_RTT_THRESHOLD, STARTUP_LAN_KBPS, STARTUP_RELAY_OR_UNKNOWN_KBPS, STARTUP_USB_KBPS,
    STARTUP_WAN_DEFAULT_KBPS, STARTUP_WAN_GOOD_KBPS, TransportPathKind, UnifiedRateController,
    initial_video_policy,
};
pub use tls::{
    AuthorizedClientRecord, AuthorizedClientsStore, ClientIdentity, ClientPermissionTier,
    HostAuthManager, HostIdentity, client_identity_dir, default_client_identity,
    format_fingerprint_hex, parse_fingerprint_hex, set_client_identity_dir, sha256_fingerprint,
};
pub use usb_bridge::{
    DEFAULT_USB_BRIDGE_PORT, MAX_USB_BRIDGE_PACKET_BYTES, UsbBridgeClient, UsbBridgePeerTracker,
    UsbBridgeServer,
};

/// Baseline/minimum time a reference P-frame stream may remain queued before triggering a new GOP IDR.
pub const REF_FRAME_STALL_MS: u64 = 200;
/// Maximum RTT-adaptive reference P-frame stall budget for high-latency WAN/5G paths.
pub const REF_FRAME_STALL_MAX_MS: u64 = 900;
/// Min/max size- and RTT-aware transmission budget for large IDR keyframes before flagging a stall
/// or aborting an actively draining prior IDR with `RESET_STREAM(1)`.
pub const IDR_FRAME_STALL_MIN_MS: u64 = 600;
pub const IDR_FRAME_STALL_MAX_MS: u64 = 1_800;
const IDR_MIN_DRAIN_BYTES_PER_SEC: u64 = 150_000;
/// Baseline/minimum time a disposable non-reference video frame may remain queued before being reset.
pub const DISPOSABLE_FRAME_STALL_MS: u64 = 80;
/// Maximum RTT-adaptive disposable frame stall budget so 150ms+ WAN frames survive 1 RTT.
pub const DISPOSABLE_FRAME_STALL_MAX_MS: u64 = 280;

/// Computes the RTT-adaptive stall budget in milliseconds for a reference P-frame:
/// `3 * rtt + 60ms`, clamped to `[REF_FRAME_STALL_MS, REF_FRAME_STALL_MAX_MS]` (`[200ms, 900ms]`).
pub fn compute_ref_frame_stall_budget_ms(rtt: Duration) -> u64 {
    (rtt.as_millis() as u64)
        .saturating_mul(3)
        .saturating_add(60)
        .clamp(REF_FRAME_STALL_MS, REF_FRAME_STALL_MAX_MS)
}

/// Computes the RTT-adaptive stall budget in milliseconds for a disposable non-reference frame:
/// `rtt + 40ms`, clamped to `[DISPOSABLE_FRAME_STALL_MS, DISPOSABLE_FRAME_STALL_MAX_MS]` (`[80ms, 280ms]`).
pub fn compute_disposable_frame_stall_budget_ms(rtt: Duration) -> u64 {
    (rtt.as_millis() as u64)
        .saturating_add(40)
        .clamp(DISPOSABLE_FRAME_STALL_MS, DISPOSABLE_FRAME_STALL_MAX_MS)
}

/// Computes the size- and RTT-aware stall budget in milliseconds for an IDR keyframe:
/// `max(600ms, 4 * rtt + payload_bytes / 150_000 B/s)` clamped to `[600ms, 1800ms]`.
pub fn compute_idr_stall_budget_ms(rtt: Duration, payload_bytes: usize) -> u64 {
    let rtt_term_ms = (rtt.as_millis() as u64).saturating_mul(4);
    let tx_term_ms = (payload_bytes as u64).saturating_mul(1_000) / IDR_MIN_DRAIN_BYTES_PER_SEC;
    rtt_term_ms
        .saturating_add(tx_term_ms)
        .clamp(IDR_FRAME_STALL_MIN_MS, IDR_FRAME_STALL_MAX_MS)
}
/// Max wait on `conn.open_uni()` when transmitting a video frame so uni-stream quota exhaustion
/// never stalls keyframe recovery indefinitely.
pub const VIDEO_OPEN_UNI_TIMEOUT: Duration = Duration::from_millis(500);
/// Hard cap on pre-authentication `ControlMessage::Hello` frames on Stream-0 (16 KiB).
pub const MAX_PREAUTH_HELLO_BYTES: usize = 16 * 1024;
/// Maximum concurrent pre-authentication handshakes driven by `VelaServer::accept()`.
pub const MAX_CONCURRENT_PREAUTH_HANDSHAKES: usize = 24;
/// Bounded stack chunk size used for incremental stream reads (zero upfront `vec![0u8; len]`).
const INCREMENTAL_READ_CHUNK_BYTES: usize = 16 * 1024;
/// Maximum concurrent `BinaryAsset` (`0x07`) uni-stream readers per session.
const MAX_CONCURRENT_BINARY_ASSET_READS: usize = 16;
/// Maximum concurrent heavy (`> 64 KiB`) `BinaryAsset` readers per session.
const MAX_CONCURRENT_HEAVY_ASSET_READS: usize = 4;
/// Payload size threshold above which a `BinaryAsset` stream acquires a heavy-asset permit.
const BINARY_ASSET_HEAVY_THRESHOLD_BYTES: usize = 64 * 1024;
/// Maximum concurrent persistent `FastInput` (`0x05`) uni-streams accepted per session.
const MAX_CONCURRENT_FAST_INPUT_STREAMS: usize = 4;
/// Maximum concurrent persistent `CursorUpdate` (`0x06`) uni-streams accepted per session.
const MAX_CONCURRENT_CURSOR_UPDATE_STREAMS: usize = 4;
/// Max out-of-order video frames buffered within a GOP to heal Wi-Fi/Tailscale 120fps stream
/// reordering without ever feeding out-of-order IPPP frames to the hardware decoder.
pub const MAX_VIDEO_REORDER_FRAMES: usize = 32;
/// Decoder hints are optional. Keep two Android continuity windows even if never drained.
const MAX_SKIPPED_DISPOSABLE_IDS: usize = 128;
/// Minimum & maximum reorder gap timeout for unconfirmed/reference video frames.
/// Confirmed disposable drops skip in 0ms via `disposable_skip_rx`; reference frames are
/// allowed `3 * RTT` clamped to `[80ms, 200ms]` so normal 1-RTT QUIC retransmissions on
/// Wi-Fi/5G/Tailscale heal cleanly without triggering false IDR freeze spirals.
pub const VIDEO_REORDER_TIMEOUT_MIN: Duration = Duration::from_millis(80);
pub const VIDEO_REORDER_TIMEOUT_MAX: Duration = Duration::from_millis(200);
pub const VIDEO_REORDER_TIMEOUT: Duration = VIDEO_REORDER_TIMEOUT_MIN;
/// RTT- and jitter-aware reorder gap timeout bounds for `vela-rtc` datagram sessions. Aligned
/// strictly `>= FrameReassembler::delivery_deadline_for_rtt_and_jitter` (`260..=750ms`) so
/// `VideoReorderBuffer` never skips an in-recovery reference frame early and trips Android's
/// `NdkVideoDecoder` `!continuous` keyframe freeze spiral.
pub const RTC_VIDEO_REORDER_TIMEOUT_MIN: Duration = Duration::from_millis(280);
pub const RTC_VIDEO_REORDER_TIMEOUT_MAX: Duration = Duration::from_millis(800);

pub fn compute_video_reorder_timeout(rtt: Duration) -> Duration {
    rtt.saturating_mul(3)
        .clamp(VIDEO_REORDER_TIMEOUT_MIN, VIDEO_REORDER_TIMEOUT_MAX)
}

pub fn compute_rtc_video_reorder_timeout(rtt: Duration, jitter: Duration) -> Duration {
    rtt.saturating_mul(3)
        .saturating_add(jitter.saturating_mul(3))
        .saturating_add(Duration::from_millis(40))
        .clamp(RTC_VIDEO_REORDER_TIMEOUT_MIN, RTC_VIDEO_REORDER_TIMEOUT_MAX)
}
/// Max bytes accepted for a single video/still stream payload (16 MiB safety bound).
pub const MAX_MEDIA_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Max bytes accepted for a single audio packet payload (64 KiB safety bound).
pub const MAX_AUDIO_FRAME_BYTES: usize = 64 * 1024;
/// Max bytes accepted for a single client-rendered cursor PNG payload (256 KiB safety bound).
pub const MAX_CURSOR_IMAGE_BYTES: usize = 256 * 1024;
/// Max bytes accepted for a single low-priority binary asset payload (`0x07`, 8 MiB safety bound).
pub const MAX_BINARY_ASSET_BYTES: usize = 8 * 1024 * 1024;
/// Hard ceiling on incoming peer file transfers accepted by `accept_file_stream` (512 MiB).
pub const MAX_INCOMING_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// Streaming chunk size for secondary bidi QUIC file transfers (64 KiB; never buffers whole files).
pub const FILE_STREAM_CHUNK_BYTES: usize = 64 * 1024;
/// Minimum transferred bytes between throttled intermediate `FileProgress` updates (512 KiB).
pub const FILE_PROGRESS_MIN_BYTES: u64 = 512 * 1024;
/// Minimum wall-clock interval between throttled intermediate `FileProgress` updates (250ms).
pub const FILE_PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(250);
/// 1-byte acknowledgment written by file receiver when stream size & write succeed.
pub const FILE_STREAM_ACK_OK: u8 = 0x01;

/// Authorization hook invoked inside `accept_file_stream` with `(transfer_id, size_bytes)`
/// BEFORE any temporary file is created on disk.
pub type FileTransferAuthorizer = Arc<dyn Fn(u64, u64) -> bool + Send + Sync>;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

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

fn is_symlink_or_reparse_point(meta: &std::fs::Metadata) -> bool {
    let is_symlink = meta.file_type().is_symlink();
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        is_symlink || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        is_symlink
    }
}

fn ensure_safe_dest_dir(dest_dir: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(dest_dir) {
        Ok(meta) => {
            if is_symlink_or_reparse_point(&meta) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "destination directory must not be a symlink or reparse point",
                ));
            }
            if !meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "destination path exists and is not a directory",
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut cur = dest_dir.parent();
            while let Some(parent) = cur {
                if parent.as_os_str().is_empty() {
                    break;
                }
                match std::fs::symlink_metadata(parent) {
                    Ok(meta) => {
                        if is_symlink_or_reparse_point(&meta) {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "destination parent directory is a symlink or reparse point",
                            ));
                        }
                        if !meta.is_dir() {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "destination parent exists and is not a directory",
                            ));
                        }
                        break;
                    }
                    Err(pe) if pe.kind() == std::io::ErrorKind::NotFound => {
                        cur = parent.parent();
                    }
                    Err(pe) => return Err(pe),
                }
            }
            std::fs::create_dir_all(dest_dir)?;
            let meta = std::fs::symlink_metadata(dest_dir)?;
            if is_symlink_or_reparse_point(&meta) || !meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "created destination directory is a symlink or reparse point",
                ));
            }
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

fn format_read_exact_error(err: &quinn::ReadExactError) -> String {
    match err {
        quinn::ReadExactError::ReadError(quinn::ReadError::ConnectionLost(conn_err)) => {
            format!("connection lost ({conn_err})")
        }
        other => other.to_string(),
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

fn close_p2p_endpoint(p2p_ep: &iroh::Endpoint, runtime: Option<&tokio::runtime::Handle>) {
    if p2p_ep.is_closed() {
        return;
    }
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let ep = p2p_ep.clone();
        handle.spawn(async move {
            ep.close().await;
        });
    } else if let Some(handle) = runtime {
        // Synchronous caller outside a Tokio worker thread (e.g. Windows `shutdown_host_cleanly`
        // or macOS `vela_server_stop`): close cleanly within a short bound before runtime teardown
        // so `iroh::Endpoint` never logs an ungraceful abort on Drop.
        let ep = p2p_ep.clone();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle.block_on(async move {
                let _ = tokio::time::timeout(Duration::from_millis(800), ep.close()).await;
            });
        }));
    }
}

struct OwnedP2pEndpoint {
    endpoint: iroh::Endpoint,
    runtime: Option<tokio::runtime::Handle>,
}

impl OwnedP2pEndpoint {
    fn new(endpoint: iroh::Endpoint) -> Self {
        Self {
            endpoint,
            runtime: tokio::runtime::Handle::try_current().ok(),
        }
    }

    fn close_async(&self) {
        close_p2p_endpoint(&self.endpoint, self.runtime.as_ref());
    }
}

impl Drop for OwnedP2pEndpoint {
    fn drop(&mut self) {
        self.close_async();
    }
}

#[derive(Clone)]
enum QuicConn {
    Direct {
        conn: quinn::Connection,
        client_endpoint: Option<quinn::Endpoint>,
    },
    P2p {
        conn: iroh::endpoint::Connection,
        owned_endpoint: Option<Arc<OwnedP2pEndpoint>>,
    },
}

enum QuicSendStream {
    Direct(quinn::SendStream),
    P2p(iroh::endpoint::SendStream),
}

enum QuicRecvStream {
    Direct(quinn::RecvStream),
    P2p(iroh::endpoint::RecvStream),
}

impl QuicConn {
    async fn open_bi(&self) -> Result<(QuicSendStream, QuicRecvStream), TransportError> {
        match self {
            Self::Direct { conn, .. } => {
                let (s, r) = conn.open_bi().await?;
                Ok((QuicSendStream::Direct(s), QuicRecvStream::Direct(r)))
            }
            Self::P2p { conn, .. } => {
                let (s, r) = conn
                    .open_bi()
                    .await
                    .map_err(|e| TransportError::P2p(format!("open_bi failed: {e}")))?;
                Ok((QuicSendStream::P2p(s), QuicRecvStream::P2p(r)))
            }
        }
    }

    async fn accept_bi(&self) -> Result<(QuicSendStream, QuicRecvStream), TransportError> {
        match self {
            Self::Direct { conn, .. } => {
                let (s, r) = conn.accept_bi().await?;
                Ok((QuicSendStream::Direct(s), QuicRecvStream::Direct(r)))
            }
            Self::P2p { conn, .. } => {
                let (s, r) = conn
                    .accept_bi()
                    .await
                    .map_err(|e| TransportError::P2p(format!("accept_bi failed: {e}")))?;
                Ok((QuicSendStream::P2p(s), QuicRecvStream::P2p(r)))
            }
        }
    }

    async fn open_uni(&self) -> Result<QuicSendStream, TransportError> {
        match self {
            Self::Direct { conn, .. } => Ok(QuicSendStream::Direct(conn.open_uni().await?)),
            Self::P2p { conn, .. } => {
                let s = conn
                    .open_uni()
                    .await
                    .map_err(|e| TransportError::P2p(format!("open_uni failed: {e}")))?;
                Ok(QuicSendStream::P2p(s))
            }
        }
    }

    async fn accept_uni(&self) -> Result<QuicRecvStream, TransportError> {
        match self {
            Self::Direct { conn, .. } => Ok(QuicRecvStream::Direct(conn.accept_uni().await?)),
            Self::P2p { conn, .. } => {
                let r = conn
                    .accept_uni()
                    .await
                    .map_err(|e| TransportError::P2p(format!("accept_uni failed: {e}")))?;
                Ok(QuicRecvStream::P2p(r))
            }
        }
    }

    fn max_datagram_size(&self) -> Option<usize> {
        match self {
            Self::Direct { conn, .. } => conn.max_datagram_size(),
            Self::P2p { conn, .. } => conn.max_datagram_size(),
        }
    }

    fn datagram_send_buffer_space(&self) -> usize {
        match self {
            Self::Direct { conn, .. } => conn.datagram_send_buffer_space(),
            Self::P2p { conn, .. } => conn.datagram_send_buffer_space(),
        }
    }

    fn cwnd_bytes(&self) -> u64 {
        match self {
            Self::Direct { conn, .. } => conn.stats().path.cwnd,
            Self::P2p { conn, .. } => {
                let paths = conn.paths();
                paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next())
                    .map(|p| p.stats().cwnd)
                    .unwrap_or(0)
            }
        }
    }

    fn send_datagram(&self, data: Bytes) -> Result<(), TransportError> {
        match self {
            Self::Direct { conn, .. } => conn
                .send_datagram(data)
                .map_err(|e| TransportError::Tls(format!("send_datagram failed: {e}"))),
            Self::P2p { conn, .. } => conn
                .send_datagram(data)
                .map_err(|e| TransportError::P2p(format!("send_datagram failed: {e}"))),
        }
    }

    async fn read_datagram(&self) -> Result<Bytes, TransportError> {
        match self {
            Self::Direct { conn, .. } => Ok(conn.read_datagram().await?),
            Self::P2p { conn, .. } => conn
                .read_datagram()
                .await
                .map_err(|e| TransportError::P2p(format!("read_datagram failed: {e}"))),
        }
    }

    fn rtt(&self) -> Duration {
        match self {
            Self::Direct { conn, .. } => conn.rtt(),
            Self::P2p { conn, .. } => {
                let paths = conn.paths();
                paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next())
                    .map(|p| p.rtt())
                    .unwrap_or(Duration::from_millis(50))
            }
        }
    }

    /// Returns cumulative `(lost_packets, sent_packets, selected_path_addr, raw_congestion_events)`
    /// so `VelaSession` can maintain strictly monotonic congestion counts across path switches.
    fn stats_snapshot_with_path(&self) -> (u64, u64, Option<iroh::TransportAddr>, u64) {
        let (lost, sent, addr, cong, _, _) = self.abr_stats_snapshot_with_path();
        (lost, sent, addr, cong)
    }

    /// Returns `(lost_packets, sent_packets, selected_path_addr, raw_congestion_events, cwnd_bytes, sent_bytes)`
    /// across both direct `quinn` QUIC and `iroh` P2P sessions.
    fn abr_stats_snapshot_with_path(
        &self,
    ) -> (u64, u64, Option<iroh::TransportAddr>, u64, u64, u64) {
        match self {
            Self::Direct { conn, .. } => {
                let stats = conn.stats();
                let p = stats.path;
                (
                    p.lost_packets,
                    p.sent_packets,
                    None,
                    p.congestion_events,
                    p.cwnd,
                    stats.udp_tx.bytes,
                )
            }
            Self::P2p { conn, .. } => {
                let (lost, sent, addr, cong) = p2p::p2p_selected_path_stats(conn);
                let paths = conn.paths();
                let chosen = paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next());
                let cwnd = chosen.map(|p| p.stats().cwnd).unwrap_or(0);
                let sent_bytes = conn.stats().sent_bytes;
                (lost, sent, addr, cong, cwnd, sent_bytes)
            }
        }
    }

    fn remote_address(&self) -> SocketAddr {
        match self {
            Self::Direct { conn, .. } => normalize_mapped_v4(conn.remote_address()),
            Self::P2p { conn, .. } => {
                let paths = conn.paths();
                let chosen = paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next());
                if let Some(path) = chosen
                    && let iroh::TransportAddr::Ip(addr) = path.remote_addr()
                {
                    return normalize_mapped_v4(*addr);
                }
                SocketAddr::from(([0, 0, 0, 0], 0))
            }
        }
    }

    fn remote_label(&self) -> String {
        match self {
            Self::Direct { conn, .. } => normalize_mapped_v4(conn.remote_address()).to_string(),
            Self::P2p { conn, .. } => p2p::classify_p2p_path(conn),
        }
    }

    fn is_p2p_direct(&self) -> bool {
        match self {
            Self::Direct { .. } => false,
            Self::P2p { conn, .. } => p2p::is_p2p_direct(conn),
        }
    }

    fn path_identity(&self, is_usb_bridge: bool, observed_rtt: Option<Duration>) -> PathIdentity {
        if is_usb_bridge {
            let addr = normalize_mapped_v4(self.remote_address());
            return PathIdentity {
                kind: TransportPathKind::UsbBridge,
                is_usb_bridge: true,
                is_p2p: false,
                is_direct_ip: true,
                opaque_key: hash_path_key(1, &addr.ip().to_string()),
            };
        }
        let lan_rtt_confirmed =
            observed_rtt.is_some_and(|d| !d.is_zero() && d < Duration::from_millis(15));
        match self {
            Self::Direct { conn, .. } => {
                path_identity_for_direct_socket(conn.remote_address(), observed_rtt)
            }
            Self::P2p { conn, .. } => {
                let paths = conn.paths();
                let chosen = paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next());
                match chosen.map(|p| p.remote_addr().clone()) {
                    Some(iroh::TransportAddr::Ip(raw_addr)) => {
                        path_identity_for_p2p_ip(raw_addr, lan_rtt_confirmed)
                    }
                    Some(iroh::TransportAddr::Relay(url)) => PathIdentity {
                        kind: TransportPathKind::Relay,
                        is_usb_bridge: false,
                        is_p2p: true,
                        is_direct_ip: false,
                        opaque_key: hash_path_key(4, url.as_str()),
                    },
                    _ => PathIdentity {
                        kind: TransportPathKind::Unknown,
                        is_usb_bridge: false,
                        is_p2p: true,
                        is_direct_ip: false,
                        opaque_key: hash_path_key(5, "unknown-p2p"),
                    },
                }
            }
        }
    }

    fn peer_auth_id(&self) -> Option<String> {
        match self {
            Self::Direct { conn, .. } => tls::extract_peer_client_fingerprint(conn)
                .map(|fp| format!("tls:{}", format_fingerprint_hex(&fp))),
            Self::P2p { conn, .. } => Some(format!("p2p:{}", conn.remote_id())),
        }
    }

    fn peer_ed25519_pubkey_hex(&self) -> Option<String> {
        match self {
            Self::Direct { conn, .. } => {
                tls::extract_peer_client_ed25519_pubkey(conn).map(|pk| format_fingerprint_hex(&pk))
            }
            Self::P2p { conn, .. } => Some(conn.remote_id().to_string()),
        }
    }

    async fn rebind_network(&self) -> Result<(), TransportError> {
        match self {
            Self::Direct {
                client_endpoint: Some(ep),
                ..
            } => {
                let prefer_v6 = ep.local_addr().map(|a| a.is_ipv6()).unwrap_or(true);
                let (sock, _) = create_client_udp_socket(prefer_v6)?;
                ep.rebind(sock)?;
                Ok(())
            }
            Self::Direct {
                client_endpoint: None,
                ..
            } => Ok(()),
            Self::P2p {
                owned_endpoint: Some(ep),
                ..
            } => {
                ep.endpoint.network_change().await;
                Ok(())
            }
            Self::P2p {
                owned_endpoint: None,
                ..
            } => Ok(()),
        }
    }

    fn is_closed(&self) -> bool {
        match self {
            Self::Direct { conn, .. } => conn.close_reason().is_some(),
            Self::P2p { conn, .. } => conn.close_reason().is_some(),
        }
    }

    fn application_close_detail(&self) -> Option<(u64, String)> {
        match self {
            Self::Direct { conn, .. } => match conn.close_reason() {
                Some(quinn::ConnectionError::ApplicationClosed(close)) => Some((
                    close.error_code.into_inner(),
                    String::from_utf8_lossy(&close.reason).into_owned(),
                )),
                _ => None,
            },
            Self::P2p { conn, .. } => match conn.close_reason() {
                Some(iroh::endpoint::ConnectionError::ApplicationClosed(close)) => Some((
                    close.error_code.into_inner(),
                    String::from_utf8_lossy(&close.reason).into_owned(),
                )),
                _ => None,
            },
        }
    }

    fn close_with_code(&self, code: u32, reason: &[u8]) {
        match self {
            Self::Direct { conn, .. } => conn.close(code.into(), reason),
            Self::P2p {
                conn,
                owned_endpoint,
            } => {
                conn.close(code.into(), reason);
                if let Some(ep) = owned_endpoint {
                    ep.close_async();
                }
            }
        }
    }

    fn close(&self) {
        self.close_with_code(0, b"bye");
    }
}

impl QuicSendStream {
    async fn write_all(&mut self, buf: &[u8]) -> Result<(), TransportError> {
        match self {
            Self::Direct(s) => Ok(s.write_all(buf).await?),
            Self::P2p(s) => s
                .write_all(buf)
                .await
                .map_err(|e| TransportError::P2p(format!("stream write failed: {e}"))),
        }
    }

    fn set_priority(&self, priority: i32) {
        match self {
            Self::Direct(s) => {
                let _ = s.set_priority(priority);
            }
            Self::P2p(s) => {
                let _ = s.set_priority(priority);
            }
        }
    }

    fn finish(&mut self) {
        match self {
            Self::Direct(s) => {
                let _ = s.finish();
            }
            Self::P2p(s) => {
                let _ = s.finish();
            }
        }
    }

    fn reset(&mut self, code: u32) {
        match self {
            Self::Direct(s) => {
                let _ = s.reset(code.into());
            }
            Self::P2p(s) => {
                let _ = s.reset(code.into());
            }
        }
    }

    async fn stopped(&mut self) {
        match self {
            Self::Direct(s) => {
                let _ = s.stopped().await;
            }
            Self::P2p(s) => {
                let _ = s.stopped().await;
            }
        }
    }
}

impl QuicRecvStream {
    async fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), TransportError> {
        match self {
            Self::Direct(r) => Ok(r.read_exact(buf).await?),
            Self::P2p(r) => r
                .read_exact(buf)
                .await
                .map_err(|e| TransportError::P2p(format!("stream read_exact failed: {e}"))),
        }
    }

    /// Cancel-safe single-chunk read suitable for incremental Stream-0 control framing.
    /// Dropping the returned future before completion never consumes stream bytes.
    async fn read_control_chunk(
        &mut self,
        buf: &mut [u8],
    ) -> Result<Option<usize>, TransportError> {
        match self {
            Self::Direct(r) => r
                .read(buf)
                .await
                .map_err(|e| TransportError::Read(quinn::ReadExactError::ReadError(e))),
            Self::P2p(r) => r
                .read(buf)
                .await
                .map_err(|e| TransportError::P2p(format!("control stream read error: {e}"))),
        }
    }

    async fn read(&mut self, buf: &mut [u8]) -> Result<Option<usize>, TransportError> {
        match self {
            Self::Direct(r) => r
                .read(buf)
                .await
                .map_err(|e| TransportError::FileTransfer(format!("stream read error: {e}"))),
            Self::P2p(r) => r
                .read(buf)
                .await
                .map_err(|e| TransportError::P2p(format!("stream read error: {e}"))),
        }
    }

    async fn read_to_end(&mut self, size_limit: usize) -> Result<Vec<u8>, TransportError> {
        match self {
            Self::Direct(r) => r
                .read_to_end(size_limit)
                .await
                .map_err(|e| TransportError::P2p(format!("stream read_to_end error: {e}"))),
            Self::P2p(r) => r
                .read_to_end(size_limit)
                .await
                .map_err(|e| TransportError::P2p(format!("stream read_to_end error: {e}"))),
        }
    }

    fn stop(&mut self, code: u32) {
        match self {
            Self::Direct(r) => {
                let _ = r.stop(code.into());
            }
            Self::P2p(r) => {
                let _ = r.stop(code.into());
            }
        }
    }
}

fn normalize_mapped_v4(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => {
            if let Some(v4) = v6.ip().to_ipv4_mapped() {
                SocketAddr::from((v4, v6.port()))
            } else {
                SocketAddr::V6(v6)
            }
        }
        other => other,
    }
}

/// Builds a [`PathIdentity`] for a Direct QUIC UDP peer, hashing ONLY the normalized IP address
/// (ignoring ephemeral UDP port-only rebinds from cellular CGNAT churn so GCC/pacer/IDR do not reset).
///
/// Direct sockets (including Tailscale CGNAT `100.64.0.0/10` or local IPv6 direct) whose live
/// measured RTT is `< 10ms` (`DIRECT_MEASURED_LAN_MAX_RTT`) are classified as `LanDirect` so local
/// Tailscale LAN sessions receive full LAN-grade startup and ABR policy without false WAN
/// throttling, while RFC 1918 sockets with `rtt >= 15ms` remain `WanDirect`.
fn path_identity_for_direct_socket(
    raw_addr: SocketAddr,
    observed_rtt: Option<Duration>,
) -> PathIdentity {
    let lan_rtt_confirmed =
        observed_rtt.is_some_and(|d| !d.is_zero() && d < Duration::from_millis(15));
    let measured_lan_rtt =
        observed_rtt.is_some_and(|d| !d.is_zero() && d < DIRECT_MEASURED_LAN_MAX_RTT);
    let addr = normalize_mapped_v4(raw_addr);
    let ip = addr.ip();
    let kind = if ip.is_loopback() {
        if lan_rtt_confirmed {
            TransportPathKind::LanDirect
        } else {
            TransportPathKind::Unknown
        }
    } else if is_private_lan_ip(ip) {
        if lan_rtt_confirmed {
            TransportPathKind::LanDirect
        } else if observed_rtt.is_some() {
            TransportPathKind::WanDirect
        } else {
            TransportPathKind::Unknown
        }
    } else if measured_lan_rtt {
        TransportPathKind::LanDirect
    } else {
        TransportPathKind::WanDirect
    };
    PathIdentity {
        kind,
        is_usb_bridge: false,
        is_p2p: false,
        is_direct_ip: true,
        opaque_key: hash_path_key(2, &ip.to_string()),
    }
}

/// Builds a [`PathIdentity`] for an `iroh` P2P direct IP path, hashing ONLY the normalized IP
/// address so high-speed rail CGNAT UDP port rebinds never trigger false full BWE/pacer resets.
fn path_identity_for_p2p_ip(raw_addr: SocketAddr, lan_rtt_confirmed: bool) -> PathIdentity {
    let addr = normalize_mapped_v4(raw_addr);
    let ip = addr.ip();
    let kind = if is_private_lan_ip(ip) && lan_rtt_confirmed {
        TransportPathKind::LanDirect
    } else {
        TransportPathKind::WanDirect
    };
    PathIdentity {
        kind,
        is_usb_bridge: false,
        is_p2p: true,
        is_direct_ip: true,
        opaque_key: hash_path_key(3, &ip.to_string()),
    }
}

/// FNV-1a 64-bit hash used to build opaque `PathIdentity::opaque_key` values without exposing
/// raw IP addresses, relay URLs, or peer IDs in telemetry or logs.
fn hash_path_key(tag: u8, s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    h ^= u64::from(tag);
    h = h.wrapping_mul(0x0100_0000_01b3);
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Returns `true` strictly for RFC 1918 / link-local / IPv6 ULA & link-local private LAN
/// addresses, excluding loopback (`127/8`, `::1`) and Tailscale CGNAT (`100.64.0.0/10`).
fn is_private_lan_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let oct = v4.octets();
            let is_cgnat = oct[0] == 100 && (64..=127).contains(&oct[1]);
            !v4.is_loopback() && !is_cgnat && (v4.is_private() || v4.is_link_local())
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(mapped_v4) = v6.to_ipv4_mapped() {
                return is_private_lan_ip(std::net::IpAddr::V4(mapped_v4));
            }
            if v6.is_loopback() {
                return false;
            }
            let seg0 = v6.segments()[0];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            let is_link_local = (seg0 & 0xffc0) == 0xfe80;
            is_ula || is_link_local
        }
    }
}

/// Creates a server UDP socket for `bind_addr`.
///
/// When `bind_addr.ip().is_unspecified()` (`0.0.0.0:port` or `[::]:port`), attempts to bind a
/// dual-stack IPv6 UDP socket (`[::]:port` with `IPV6_V6ONLY = false`) so a single QUIC listener
/// accepts both native IPv6 (e.g. 5G <-> Home Broadband IPv6 direct) and IPv4 clients.
/// Gracefully falls back to IPv4 `0.0.0.0:port` (or IPv6-only `[::]:port` when explicitly
/// requested and dual-stack is refused) if the host OS disables IPv6 or dual-stack sockets.
///
/// Returns `(socket, is_dual_stack_v6)`.
/// Requested OS UDP send/receive socket buffer size (`2 MiB`) for direct QUIC listeners/clients
/// so macOS/Linux/Windows kernels do not drop 120fps Wi-Fi/LAN micro-bursts before packets hit wire.
const QUIC_UDP_SOCKET_BUFFER_BYTES: usize = 2 * 1024 * 1024;

fn tune_udp_socket_buffers(sock: &Socket) {
    let _ = sock.set_send_buffer_size(QUIC_UDP_SOCKET_BUFFER_BYTES);
    let _ = sock.set_recv_buffer_size(QUIC_UDP_SOCKET_BUFFER_BYTES);
}

fn create_server_udp_socket(bind_addr: SocketAddr) -> std::io::Result<(std::net::UdpSocket, bool)> {
    if bind_addr.ip().is_unspecified() {
        let bind_v6 = SocketAddr::V6(SocketAddrV6::new(
            Ipv6Addr::UNSPECIFIED,
            bind_addr.port(),
            0,
            0,
        ));
        if let Ok(sock) = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))
            && sock.set_only_v6(false).is_ok()
            && sock.bind(&bind_v6.into()).is_ok()
        {
            tune_udp_socket_buffers(&sock);
            return Ok((sock.into(), true));
        }
        if bind_addr.is_ipv6()
            && let Ok(sock) = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))
            && sock.bind(&bind_v6.into()).is_ok()
        {
            tune_udp_socket_buffers(&sock);
            return Ok((sock.into(), false));
        }
        let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        let bind_v4 = SocketAddr::from((Ipv4Addr::UNSPECIFIED, bind_addr.port()));
        sock.bind(&bind_v4.into())?;
        tune_udp_socket_buffers(&sock);
        return Ok((sock.into(), false));
    }

    let domain = if bind_addr.is_ipv6() {
        Domain::IPV6
    } else {
        Domain::IPV4
    };
    let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    sock.bind(&bind_addr.into())?;
    tune_udp_socket_buffers(&sock);
    Ok((sock.into(), false))
}

/// Creates a dual-stack `[::]:0` UDP socket (`IPV6_V6ONLY = false`) so one client endpoint can
/// roam seamlessly between IPv4 Wi-Fi and IPv6 5G cellular, falling back to `0.0.0.0:0` when the
/// host kernel disables IPv6.
fn create_client_udp_socket(
    prefer_dual_stack: bool,
) -> std::io::Result<(std::net::UdpSocket, bool)> {
    if prefer_dual_stack
        && let Ok(sock) = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))
        && sock.set_only_v6(false).is_ok()
    {
        let bind_v6 = SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, 0, 0, 0));
        if sock.bind(&bind_v6.into()).is_ok() {
            tune_udp_socket_buffers(&sock);
            return Ok((sock.into(), true));
        }
    }
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    let bind_v4 = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
    sock.bind(&bind_v4.into())?;
    tune_udp_socket_buffers(&sock);
    Ok((sock.into(), false))
}

/// Selects the UDP socket and the matching QUIC dial address. Prefer dual-stack
/// for IPv4/IPv6 migration, falling back to the target family when unavailable.
fn create_client_udp_socket_for_target(
    target: SocketAddr,
) -> std::io::Result<(std::net::UdpSocket, SocketAddr)> {
    // Darwin can assign [::]:0 a port already bound by 127.0.0.1. The IPv4
    // listener then gets the QUIC replies instead of the dual-stack client.
    #[cfg(target_vendor = "apple")]
    if let SocketAddr::V4(v4) = normalize_mapped_v4(target)
        && v4.ip().is_loopback()
    {
        let (sock, _) = create_client_udp_socket(false)?;
        return Ok((sock, SocketAddr::V4(v4)));
    }

    if let Ok((sock, true)) = create_client_udp_socket(true) {
        let dial_addr = match target {
            SocketAddr::V4(v4) => {
                SocketAddr::V6(SocketAddrV6::new(v4.ip().to_ipv6_mapped(), v4.port(), 0, 0))
            }
            SocketAddr::V6(_) => target,
        };
        return Ok((sock, dial_addr));
    }
    if target.is_ipv6() {
        let sock = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
        let bind_v6 = SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, 0, 0, 0));
        sock.bind(&bind_v6.into())?;
        tune_udp_socket_buffers(&sock);
        return Ok((sock.into(), target));
    }
    let (sock, _) = create_client_udp_socket(false)?;
    Ok((sock, target))
}

pub(crate) const QUIC_INITIAL_RTT: Duration = Duration::from_millis(50);
pub(crate) const QUIC_SEND_WINDOW_BYTES: u64 = 16 * 1024 * 1024;
pub(crate) const QUIC_RECEIVE_WINDOW_BYTES: u32 = 16 * 1024 * 1024;
pub(crate) const QUIC_STREAM_RECEIVE_WINDOW_BYTES: u32 = 8 * 1024 * 1024;
pub(crate) const QUIC_DATAGRAM_BUFFER_BYTES: usize = 1024 * 1024;
/// Tight CWND-aware bounds on outgoing `0x17` `VelaRtc` video datagrams allowed inside QUIC's
/// raw FIFO send buffer at once:
/// - Constrained WAN/5G/relay (`cwnd <= 64 KiB`): strictly capped to **3 shards (`3,240 B`)**,
///   physically preventing `noq-proto`'s `12,000 B` `MIN_BURST_SIZE` bucket from firing 10-packet
///   post-ACK bursts into Clash/5G TUN queues while keeping 99% of shards inside GOP/NACK-aware
///   `FramePacer`.
/// - High-bandwidth LAN/WAN (`cwnd > 64 KiB`): scales smoothly `(cwnd / 4).clamp(6 KiB, 32 KiB)`.
const QUIC_VIDEO_DATAGRAM_QUEUE_WAN_CAP_BYTES: usize = 3 * vela_protocol::RTC_MAX_DATAGRAM_BYTES;
const QUIC_VIDEO_DATAGRAM_QUEUE_WAN_CWND_THRESHOLD: u64 = 64 * 1024;
const QUIC_VIDEO_DATAGRAM_QUEUE_MIN_CAP_BYTES: usize = 6 * 1024;
const QUIC_VIDEO_DATAGRAM_QUEUE_MAX_CAP_BYTES: usize = 32 * 1024;

pub(crate) fn compute_video_datagram_queue_cap_bytes(cwnd_bytes: u64) -> usize {
    if cwnd_bytes == 0 {
        return QUIC_VIDEO_DATAGRAM_QUEUE_MAX_CAP_BYTES;
    }
    if cwnd_bytes <= QUIC_VIDEO_DATAGRAM_QUEUE_WAN_CWND_THRESHOLD {
        return QUIC_VIDEO_DATAGRAM_QUEUE_WAN_CAP_BYTES;
    }
    let quarter_cwnd = (cwnd_bytes / 4).min(usize::MAX as u64) as usize;
    quarter_cwnd.clamp(
        QUIC_VIDEO_DATAGRAM_QUEUE_MIN_CAP_BYTES,
        QUIC_VIDEO_DATAGRAM_QUEUE_MAX_CAP_BYTES,
    )
}

/// Initial QUIC congestion window (`32 KiB`, ~2.5x RFC 9002 IW10): fast slow-start to 50 Mbps
/// in <25ms on 2ms LAN without flooding a 2 Mbps TCP-DERP or 5G pipe on frame #1.
pub(crate) const DIRECT_QUIC_INITIAL_WINDOW_BYTES: u64 = 32 * 1024;
/// Minimum congestion window allowed after delay-gradient bufferbloat backoff (`16 KiB`).
pub(crate) const DIRECT_QUIC_MIN_WINDOW_BYTES: u64 = 16 * 1024;
/// Maximum congestion window on LAN/USB (`min_rtt < 15ms`): `4 MiB` (supports >1 Gbps bursts).
pub(crate) const DIRECT_QUIC_LAN_MAX_CWND_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum congestion window on WAN/5G/Tailscale/P2P (`min_rtt >= 15ms`): `1 MiB` (supports
/// ~35 Mbps at 240ms RTT / ~55 Mbps at 150ms RTT while still 16x below BBRv1's 16 MiB TUN explosions).
pub(crate) const DIRECT_QUIC_WAN_MAX_CWND_BYTES: u64 = 1024 * 1024;
/// Sliding window duration (`20s`) for `DelayBoundState`'s min-RTT baseline so Wi-Fi <-> 5G
/// roaming cleanly re-anchors without mistaking a new higher physical RTT for queue bloat.
const DIRECT_QUIC_MIN_RTT_WINDOW: Duration = Duration::from_secs(20);
/// Bucket duration (`250ms`) for the O(1) monotonic min-RTT deque (<= 81 entries over 20s).
const DIRECT_QUIC_MIN_RTT_BUCKET: Duration = Duration::from_millis(250);
/// Minimum queuing delay excess (`50ms`) above `min_rtt` required to classify bufferbloat.
const DIRECT_QUIC_BLOAT_MIN_EXCESS: Duration = Duration::from_millis(50);
/// Minimum cooldown between consecutive delay-driven congestion trims.
const DIRECT_QUIC_DELAY_TRIM_MIN_COOLDOWN: Duration = Duration::from_millis(150);
/// Catastrophic single-RTT burst loss threshold (`40 * MTU`, ~48 KiB at `>= 30%` loss ratio)
/// that immediately engages WAN `loss_cap_bytes` backoff (e.g., an unpaced burst blowing out a
/// shallow Tailscale/WireGuard/DERP queue with `lost=283/328`).
const DIRECT_QUIC_CATASTROPHIC_LOSS_MTU_MULT: u64 = 40;
const DIRECT_QUIC_CATASTROPHIC_LOSS_RATIO_PCT: u64 = 30;
/// Catastrophic blowout threshold (`>= 80 * MTU`, ~96 KiB lost AND `>= 70%` loss while
/// `cwnd >= 256 KiB`) where `loss_cap_bytes` also overrides a stale/inflated cooperative
/// `rtc_cwnd_floor` (e.g., `lost=283/328` = 86% shallow WAN/DERP queue blowout at 1 MiB cwnd).
/// Below this blackout regime, active `VelaRtc` sessions rely on GCC/TWCC's reordering-immune loss
/// detector so QUIC's 3-packet reordering threshold on jittery 5G / 240ms WAN links never starves
/// the media pacer.
const DIRECT_QUIC_RTC_OVERRIDE_LOSS_MTU_MULT: u64 = 80;
const DIRECT_QUIC_RTC_OVERRIDE_LOSS_RATIO_PCT: u64 = 70;
const DIRECT_QUIC_RTC_OVERRIDE_MIN_CWND_BYTES: u64 = 256 * 1024;
/// Sustained severe-loss threshold (`16 * MTU`, ~19.2 KiB at `>= 15%` loss ratio) requiring two
/// consecutive severe-loss epochs so a single isolated 5G jitter reordering spike never triggers
/// false backoff while persistent shallow-queue overflow still backs off smoothly.
const DIRECT_QUIC_SUSTAINED_LOSS_MTU_MULT: u64 = 16;
const DIRECT_QUIC_SUSTAINED_LOSS_RATIO_PCT: u64 = 15;

/// Pure, transport-agnostic delay- and BDP-bounding state shared by BOTH Direct QUIC (`quinn`)
/// and `iroh` P2P (`noq-proto`) CUBIC wrappers so direct UDP, VPN/TUN, and P2P hole-punch/relay
/// paths share identical anti-bufferbloat and anti-4K-collapse physics with zero split-brain code.
/// Computes the cooperative BDP congestion-window floor for active `VelaRtc` sessions so
/// random 0.5%..3% packet loss (handled by 0-RTT FEC + GCC) never causes loss-based CUBIC to
/// starve the media pacer on high-RTT 5G/WAN links.
pub(crate) fn compute_rtc_cwnd_floor_bytes(pacing_rate_bps: u64, srtt: Duration) -> u64 {
    if pacing_rate_bps == 0 {
        return 0;
    }
    let srtt_secs = srtt.max(Duration::from_millis(20)).as_secs_f64();
    let bdp_bytes = ((pacing_rate_bps as f64 / 8.0) * srtt_secs * 1.35).round() as u64;
    bdp_bytes.clamp(
        DIRECT_QUIC_INITIAL_WINDOW_BYTES,
        DIRECT_QUIC_WAN_MAX_CWND_BYTES,
    )
}

#[derive(Debug, Clone)]
pub(crate) struct DelayBoundState {
    current_mtu: u64,
    min_rtt_window: VecDeque<(Instant, Duration)>,
    current_min_rtt_bucket: Option<(Instant, Duration)>,
    min_rtt: Option<Duration>,
    latest_srtt: Option<Duration>,
    delay_cap_bytes: u64,
    loss_cap_bytes: u64,
    loss_cap_overrides_rtc_floor: bool,
    consecutive_bloat_acks: u32,
    last_delay_trim_at: Option<Instant>,
    last_in_flight_bytes: u64,
    in_persistent_congestion: bool,
    seen_real_rtt_sample: bool,
    loss_window_start: Option<Instant>,
    loss_window_lost_bytes: u64,
    loss_window_acked_bytes: u64,
    prev_loss_window_acked_bytes: u64,
    last_severe_loss_epoch_at: Option<Instant>,
    last_loss_trim_at: Option<Instant>,
    rtc_cwnd_floor: Arc<AtomicU64>,
}

impl DelayBoundState {
    pub(crate) fn with_rtc_cwnd_floor(current_mtu: u16, rtc_cwnd_floor: Arc<AtomicU64>) -> Self {
        Self {
            current_mtu: u64::from(current_mtu),
            min_rtt_window: VecDeque::with_capacity(96),
            current_min_rtt_bucket: None,
            min_rtt: None,
            latest_srtt: None,
            delay_cap_bytes: u64::MAX,
            loss_cap_bytes: u64::MAX,
            loss_cap_overrides_rtc_floor: false,
            consecutive_bloat_acks: 0,
            last_delay_trim_at: None,
            last_in_flight_bytes: 0,
            in_persistent_congestion: false,
            seen_real_rtt_sample: false,
            loss_window_start: None,
            loss_window_lost_bytes: 0,
            loss_window_acked_bytes: 0,
            prev_loss_window_acked_bytes: 0,
            last_severe_loss_epoch_at: None,
            last_loss_trim_at: None,
            rtc_cwnd_floor,
        }
    }

    /// Returns `true` when `quinn-proto` / `noq-proto` invokes `Controller::on_ack` on the
    /// first ACK batch BEFORE `RttEstimator::update` has replaced synthetic `QUIC_INITIAL_RTT`
    /// (`50ms`) with the real measured path RTT. Skipping that uninitialized sample prevents
    /// poisoning `min_rtt_window` for 20 seconds on >= 100ms WAN links.
    pub(crate) fn should_skip_uninitialized_initial_rtt(
        &mut self,
        now: Instant,
        sent: Instant,
        srtt: Duration,
        estimator_min_rtt: Duration,
    ) -> bool {
        if !self.seen_real_rtt_sample
            && srtt == QUIC_INITIAL_RTT
            && estimator_min_rtt == QUIC_INITIAL_RTT
            && now
                .saturating_duration_since(sent)
                .abs_diff(QUIC_INITIAL_RTT)
                > Duration::from_millis(10)
        {
            return true;
        }
        self.seen_real_rtt_sample = true;
        false
    }

    fn record_rtt_sample(&mut self, now: Instant, srtt: Duration) -> Duration {
        let sample = srtt.max(Duration::from_millis(1));
        self.latest_srtt = Some(sample);

        match self.current_min_rtt_bucket {
            Some((bucket_start, bucket_min)) => {
                if now.saturating_duration_since(bucket_start) >= DIRECT_QUIC_MIN_RTT_BUCKET {
                    while let Some(&(_, back_rtt)) = self.min_rtt_window.back() {
                        if back_rtt >= bucket_min {
                            self.min_rtt_window.pop_back();
                        } else {
                            break;
                        }
                    }
                    self.min_rtt_window.push_back((bucket_start, bucket_min));
                    self.current_min_rtt_bucket = Some((now, sample));
                } else {
                    self.current_min_rtt_bucket = Some((bucket_start, bucket_min.min(sample)));
                }
            }
            None => {
                self.current_min_rtt_bucket = Some((now, sample));
            }
        }

        while let Some(&(ts, _)) = self.min_rtt_window.front() {
            if now.saturating_duration_since(ts) > DIRECT_QUIC_MIN_RTT_WINDOW {
                self.min_rtt_window.pop_front();
            } else {
                break;
            }
        }

        let bucket_min = self
            .current_min_rtt_bucket
            .map(|(_, r)| r)
            .unwrap_or(sample);
        let min_rtt = self
            .min_rtt_window
            .front()
            .map(|&(_, r)| r.min(bucket_min))
            .unwrap_or(bucket_min);
        self.min_rtt = Some(min_rtt);
        min_rtt
    }

    pub(crate) fn path_max_cwnd(&self) -> u64 {
        match self.min_rtt {
            Some(r) if r >= Duration::from_millis(15) => DIRECT_QUIC_WAN_MAX_CWND_BYTES,
            _ => DIRECT_QUIC_LAN_MAX_CWND_BYTES,
        }
    }

    pub(crate) fn effective_window(&self, inner_window: u64) -> u64 {
        let floor = (2 * self.current_mtu).max(DIRECT_QUIC_MIN_WINDOW_BYTES);
        let raw = inner_window.min(self.path_max_cwnd());
        if self.in_persistent_congestion {
            return (2 * self.current_mtu)
                .min(raw)
                .min(self.delay_cap_bytes)
                .min(self.loss_cap_bytes);
        }
        let rtc_floor = self.rtc_cwnd_floor.load(Ordering::Relaxed);
        let effective_floor = floor.max(rtc_floor).min(self.path_max_cwnd());
        let mut backed = raw.max(effective_floor);
        if self.loss_cap_bytes < u64::MAX {
            let loss_floor = if self.loss_cap_overrides_rtc_floor {
                floor
            } else {
                effective_floor
            };
            backed = backed.min(self.loss_cap_bytes).max(loss_floor);
        }
        if self.delay_cap_bytes < u64::MAX {
            backed.min(self.delay_cap_bytes).max(floor)
        } else {
            backed
        }
    }

    /// Returns `(pacing_rate_bytes_per_sec, send_quantum_bytes)` for non-LAN WAN/5G/P2P paths
    /// (`min_rtt >= 15ms`) so `noq-proto`'s token-bucket pacer drips packets smoothly with a
    /// `2 * MTU` (`2.4 KiB`) micro-burst quantum instead of firing `10 * MTU` (`12 KiB`) spikes
    /// straight into finite Clash TUN / cross-ISP UDP policers. Returns `None` on LAN (`< 15ms`)
    /// for zero hot-path pacing tax.
    pub(crate) fn wan_pacing_metrics(&self, effective_cwnd: u64) -> Option<(u64, u64)> {
        let min_rtt = self.min_rtt?;
        if min_rtt < Duration::from_millis(15) {
            return None;
        }
        let srtt = self
            .latest_srtt
            .unwrap_or(min_rtt)
            .max(Duration::from_millis(5));
        let pacing_rate_bps = ((effective_cwnd as f64) * 1.15 / srtt.as_secs_f64())
            .round()
            .max(125_000.0) as u64;
        let send_quantum = (2 * self.current_mtu).max(2_400);
        Some((pacing_rate_bps, send_quantum))
    }

    /// Updates delay-bloat tracking on an ACK tick and returns `true` when sustained queuing bloat
    /// requires issuing an RFC 8312 ECN-equivalent backoff on the wrapped CUBIC controller.
    pub(crate) fn on_ack_rtt(
        &mut self,
        now: Instant,
        bytes: u64,
        app_limited: bool,
        srtt: Duration,
        inner_window: u64,
    ) -> bool {
        self.in_persistent_congestion = false;
        let min_rtt = self.record_rtt_sample(now, srtt);
        let rtt_window = srtt.max(Duration::from_millis(50));
        self.roll_loss_window_if_expired(now, rtt_window);
        self.loss_window_acked_bytes = self.loss_window_acked_bytes.saturating_add(bytes);
        let excess = srtt.saturating_sub(min_rtt);
        let bloat_threshold = (min_rtt / 2).max(DIRECT_QUIC_BLOAT_MIN_EXCESS);
        let recover_threshold = bloat_threshold / 2;

        // 5G RRC/DRX idle radio sleep naturally spikes keepalive RTT (35ms -> 200-367ms) with tiny
        // bytes in flight. Standing bufferbloat is physically impossible while app-limited; ignore
        // idle DRX spikes so cwnd is never slashed on a static desktop.
        let idle_or_app_limited = app_limited
            || (bytes < self.current_mtu && self.last_in_flight_bytes < 2 * self.current_mtu);

        if excess >= bloat_threshold && !idle_or_app_limited {
            self.consecutive_bloat_acks = self.consecutive_bloat_acks.saturating_add(1);
            let cooldown = srtt.max(DIRECT_QUIC_DELAY_TRIM_MIN_COOLDOWN);
            let cooldown_elapsed = self
                .last_delay_trim_at
                .is_none_or(|last| now.saturating_duration_since(last) >= cooldown);
            if self.consecutive_bloat_acks >= 2 && cooldown_elapsed {
                let current = self.effective_window(inner_window);
                let next_cap = ((current * 3) / 4).max(DIRECT_QUIC_MIN_WINDOW_BYTES);
                self.delay_cap_bytes = self.delay_cap_bytes.min(next_cap);
                self.last_delay_trim_at = Some(now);
                self.consecutive_bloat_acks = 0;
                // Only issue RFC 8312 ECN backoff on inner CUBIC when its 0.7x cut stays at or
                // above `DIRECT_QUIC_MIN_WINDOW_BYTES`, so zero-loss delay trims never push `cwnd`
                // below the 16 KiB floor while genuine packet loss can still back off freely.
                return (inner_window.saturating_mul(7) / 10) >= DIRECT_QUIC_MIN_WINDOW_BYTES;
            }
        } else {
            self.consecutive_bloat_acks = 0;
            if excess <= recover_threshold && self.delay_cap_bytes < u64::MAX {
                let step = bytes.max(self.current_mtu);
                let next = self.delay_cap_bytes.saturating_add(step);
                if next >= self.path_max_cwnd() {
                    self.delay_cap_bytes = u64::MAX;
                } else {
                    self.delay_cap_bytes = next;
                }
            }
            let loss_cooldown = srtt.max(DIRECT_QUIC_DELAY_TRIM_MIN_COOLDOWN);
            let loss_cooled_down = self
                .last_loss_trim_at
                .is_none_or(|last| now.saturating_duration_since(last) >= loss_cooldown);
            if excess <= recover_threshold && self.loss_cap_bytes < u64::MAX && loss_cooled_down {
                // Gentle congestion-avoidance probe (~1/8 of acked bytes, i.e. ~+12.5% per clean
                // RTT rather than +100% Slow Start) so shallow drop-tail WAN/DERP queues with low
                // RTT excess do not snap straight back to 1 MiB in a single RTT after cooldown.
                let step = (bytes / 8).max(1);
                let next = self.loss_cap_bytes.saturating_add(step);
                if next >= self.path_max_cwnd() {
                    self.loss_cap_bytes = u64::MAX;
                    self.loss_cap_overrides_rtc_floor = false;
                } else {
                    self.loss_cap_bytes = next;
                    let rtc_floor = self.rtc_cwnd_floor.load(Ordering::Relaxed);
                    if self.loss_cap_overrides_rtc_floor && rtc_floor > 0 && next >= rtc_floor {
                        self.loss_cap_overrides_rtc_floor = false;
                    }
                }
            }
        }
        false
    }

    fn roll_loss_window_if_expired(&mut self, now: Instant, rtt_window: Duration) {
        match self.loss_window_start {
            None => {
                self.loss_window_start = Some(now);
                self.loss_window_lost_bytes = 0;
                self.loss_window_acked_bytes = 0;
                self.prev_loss_window_acked_bytes = 0;
            }
            Some(start) => {
                let elapsed = now.saturating_duration_since(start);
                if elapsed > rtt_window {
                    // A clean full RTT with zero loss breaks any consecutive severe-loss streak so
                    // periodic 5G radio jitter spikes (e.g. every 500ms) never accumulate across clean RTTs.
                    if self.loss_window_lost_bytes == 0 && self.loss_window_acked_bytes > 0 {
                        self.last_severe_loss_epoch_at = None;
                    }
                    self.prev_loss_window_acked_bytes = if elapsed <= rtt_window.saturating_mul(2) {
                        self.loss_window_acked_bytes
                    } else {
                        0
                    };
                    self.loss_window_start = Some(now);
                    self.loss_window_lost_bytes = 0;
                    self.loss_window_acked_bytes = 0;
                }
            }
        }
    }

    pub(crate) fn on_congestion_event(
        &mut self,
        now: Instant,
        inner_window: u64,
        is_persistent_congestion: bool,
        lost_bytes: u64,
    ) {
        self.in_persistent_congestion = is_persistent_congestion;
        if self.delay_cap_bytes < u64::MAX {
            self.delay_cap_bytes = self
                .delay_cap_bytes
                .min(inner_window.max(DIRECT_QUIC_MIN_WINDOW_BYTES));
        }
        if is_persistent_congestion || lost_bytes == 0 {
            return;
        }
        let Some(min_rtt) = self.min_rtt else {
            return;
        };
        if min_rtt < Duration::from_millis(15) {
            return;
        }

        let rtt_window = self
            .latest_srtt
            .unwrap_or(min_rtt)
            .max(Duration::from_millis(50));
        self.roll_loss_window_if_expired(now, rtt_window);
        self.loss_window_lost_bytes = self.loss_window_lost_bytes.saturating_add(lost_bytes);

        // Two-epoch delivery baseline prevents tumbling-window boundary spikes (e.g., 1ms after
        // window rollover) from misclassifying 1%..3% random WAN loss as 100% loss.
        let reference_acked = self
            .loss_window_acked_bytes
            .max(self.prev_loss_window_acked_bytes);
        let window_total = reference_acked
            .saturating_add(self.loss_window_lost_bytes)
            .max(self.last_in_flight_bytes)
            .max(1);
        let loss_pct = self.loss_window_lost_bytes.saturating_mul(100) / window_total;

        let catastrophic_burst = self.loss_window_lost_bytes
            >= DIRECT_QUIC_CATASTROPHIC_LOSS_MTU_MULT.saturating_mul(self.current_mtu)
            && loss_pct >= DIRECT_QUIC_CATASTROPHIC_LOSS_RATIO_PCT;
        let sustained_severe = self.loss_window_lost_bytes
            >= DIRECT_QUIC_SUSTAINED_LOSS_MTU_MULT.saturating_mul(self.current_mtu)
            && loss_pct >= DIRECT_QUIC_SUSTAINED_LOSS_RATIO_PCT;

        let cooldown = rtt_window.max(DIRECT_QUIC_DELAY_TRIM_MIN_COOLDOWN);
        let cooldown_elapsed = self
            .last_loss_trim_at
            .is_none_or(|last| now.saturating_duration_since(last) >= cooldown);

        let should_trim = if catastrophic_burst {
            true
        } else if sustained_severe {
            // Require a prior severe-loss epoch within back-to-back RTTs (at least 1 RTT apart,
            // at most 3 RTTs apart, with no clean zero-loss RTT in between) so isolated 5G jitter
            // spikes never trim cwnd, while persistent shallow-queue overflow backs off smoothly.
            let min_gap = rtt_window;
            let max_gap = rtt_window.saturating_mul(3);
            match self.last_severe_loss_epoch_at {
                Some(prev) => {
                    let delta = now.saturating_duration_since(prev);
                    if delta >= min_gap && delta <= max_gap {
                        true
                    } else if delta > max_gap {
                        self.last_severe_loss_epoch_at = Some(now);
                        false
                    } else {
                        false
                    }
                }
                None => {
                    self.last_severe_loss_epoch_at = Some(now);
                    false
                }
            }
        } else {
            false
        };

        if should_trim {
            let current = self.effective_window(inner_window);
            let next_cap = ((current.saturating_mul(7)) / 10).max(DIRECT_QUIC_MIN_WINDOW_BYTES);
            let rtc_floor = self.rtc_cwnd_floor.load(Ordering::Relaxed);
            let catastrophic_override_rtc = rtc_floor > 0
                && catastrophic_burst
                && self.loss_window_lost_bytes
                    >= DIRECT_QUIC_RTC_OVERRIDE_LOSS_MTU_MULT.saturating_mul(self.current_mtu)
                && loss_pct >= DIRECT_QUIC_RTC_OVERRIDE_LOSS_RATIO_PCT
                && current >= DIRECT_QUIC_RTC_OVERRIDE_MIN_CWND_BYTES;
            // Allow immediate escalation from a non-override trim to a catastrophic RTC-floor
            // override within the same burst (e.g. incremental `cong=28` loss reports crossing
            // 48 KiB before crossing 96 KiB & 70%), while still rate-limiting repeated cuts.
            let can_escalate_override =
                catastrophic_override_rtc && !self.loss_cap_overrides_rtc_floor;
            if cooldown_elapsed || can_escalate_override {
                let target_cap = if rtc_floor == 0 || catastrophic_override_rtc {
                    next_cap
                } else {
                    // Keep VelaRtc's GCC/TWCC-verified BDP floor intact against QUIC packet-threshold
                    // reordering on jittery 5G links while still capping excess BBR cwnd above BDP.
                    next_cap.max(rtc_floor.min(self.path_max_cwnd()))
                };
                // Only apply the trim, arm cooldown, and reset the loss window when the cap
                // actually reduces `current` (or escalates to RTC-floor override). Otherwise an
                // early 48 KiB threshold hit blocked by `rtc_floor` would wipe `loss_window_lost_bytes`
                // and prevent incremental `cong=28` calls in the same burst from ever reaching the
                // 96 KiB & 70% catastrophic override threshold!
                if target_cap < current || can_escalate_override {
                    if catastrophic_override_rtc {
                        self.loss_cap_overrides_rtc_floor = true;
                    }
                    self.loss_cap_bytes = self.loss_cap_bytes.min(target_cap);
                    self.last_loss_trim_at = Some(now);
                    self.last_severe_loss_epoch_at = Some(now);
                    self.loss_window_start = Some(now);
                    self.loss_window_lost_bytes = 0;
                    self.loss_window_acked_bytes = 0;
                    self.prev_loss_window_acked_bytes = reference_acked;
                }
            }
        }
    }

    pub(crate) fn on_mtu_update(&mut self, new_mtu: u16) {
        self.current_mtu = u64::from(new_mtu);
    }

    pub(crate) fn set_in_flight(&mut self, in_flight: u64) {
        self.last_in_flight_bytes = in_flight;
    }

    #[cfg(test)]
    pub(crate) fn delay_cap_bytes(&self) -> u64 {
        self.delay_cap_bytes
    }

    #[cfg(test)]
    pub(crate) fn loss_cap_bytes(&self) -> u64 {
        self.loss_cap_bytes
    }

    #[cfg(test)]
    pub(crate) fn min_rtt_window_len(&self) -> usize {
        self.min_rtt_window.len()
    }
}

/// First-principles delay- & BDP-bounded QUIC congestion controller wrapping `quinn::Bbr`.
///
/// Eliminates BOTH real-world failure modes observed on 5G / Tailscale DERP / FlClash TUN paths:
/// 1. **Zero Bufferbloat on TCP-backed DERP / Proxy TUNs**: Plain BBRv1 can still build standing
///    queues over buffered TCP tunnels. Whenever smoothed RTT exceeds
///    `min_rtt + max(50ms, min_rtt / 2)` for two consecutive ACK ticks, this controller triggers
///    a native ECN-equivalent notification and tightens a smooth `delay_cap_bytes` ceiling until
///    queuing drains, while keeping BBR's rate/delay immunity to 5% random WAN loss + reordering.
/// 2. **Zero 16 MiB ACK-Compression Hallucination**: Caps `cwnd` at `4 MiB` on LAN (`min_rtt < 15ms`)
///    and `1 MiB` on WAN (`min_rtt >= 15ms`), preserving zero-tax 50 Mbps LAN 120fps.
/// 3. **RFC 9002 Persistent Congestion Collapse**: Enforces `2 * MTU` collapse directly in
///    `DelayBoundState::effective_window` since `quinn::Bbr` ignores `is_persistent_congestion`.
#[derive(Debug, Clone)]
pub(crate) struct DelayBoundedBbrConfig {
    bbr: Arc<quinn::congestion::BbrConfig>,
    rtc_cwnd_floor: Arc<AtomicU64>,
}

impl DelayBoundedBbrConfig {
    pub(crate) fn with_rtc_cwnd_floor(rtc_cwnd_floor: Arc<AtomicU64>) -> Self {
        let mut bbr = quinn::congestion::BbrConfig::default();
        bbr.initial_window(DIRECT_QUIC_INITIAL_WINDOW_BYTES);
        Self {
            bbr: Arc::new(bbr),
            rtc_cwnd_floor,
        }
    }
}

impl Default for DelayBoundedBbrConfig {
    fn default() -> Self {
        Self::with_rtc_cwnd_floor(Arc::new(AtomicU64::new(0)))
    }
}

impl quinn::congestion::ControllerFactory for DelayBoundedBbrConfig {
    fn build(
        self: Arc<Self>,
        now: Instant,
        current_mtu: u16,
    ) -> Box<dyn quinn::congestion::Controller> {
        let inner = quinn::congestion::ControllerFactory::build(self.bbr.clone(), now, current_mtu);
        Box::new(DelayBoundedBbr {
            inner,
            state: DelayBoundState::with_rtc_cwnd_floor(current_mtu, self.rtc_cwnd_floor.clone()),
        })
    }
}

struct DelayBoundedBbr {
    inner: Box<dyn quinn::congestion::Controller>,
    state: DelayBoundState,
}

impl DelayBoundedBbr {
    #[cfg(test)]
    fn path_max_cwnd(&self) -> u64 {
        self.state.path_max_cwnd()
    }

    fn effective_window(&self) -> u64 {
        self.state.effective_window(self.inner.window())
    }

    fn handle_ack_rtt(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        app_limited: bool,
        srtt: Duration,
    ) {
        if self
            .state
            .on_ack_rtt(now, bytes, app_limited, srtt, self.inner.window())
        {
            self.inner.on_congestion_event(now, sent, false, 0);
        }
    }
}

impl quinn::congestion::Controller for DelayBoundedBbr {
    fn on_sent(&mut self, now: Instant, bytes: u64, last_packet_number: u64) {
        self.inner.on_sent(now, bytes, last_packet_number);
    }

    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        app_limited: bool,
        rtt: &quinn_proto::RttEstimator,
    ) {
        self.inner.on_ack(now, sent, bytes, app_limited, rtt);
        let srtt = rtt.get();
        if !self
            .state
            .should_skip_uninitialized_initial_rtt(now, sent, srtt, rtt.min())
        {
            self.handle_ack_rtt(now, sent, bytes, app_limited, srtt);
        }
    }

    fn on_end_acks(
        &mut self,
        now: Instant,
        in_flight: u64,
        app_limited: bool,
        largest_packet_num_acked: Option<u64>,
    ) {
        self.state.set_in_flight(in_flight);
        self.inner
            .on_end_acks(now, in_flight, app_limited, largest_packet_num_acked);
    }

    fn on_congestion_event(
        &mut self,
        now: Instant,
        sent: Instant,
        is_persistent_congestion: bool,
        lost_bytes: u64,
    ) {
        self.inner
            .on_congestion_event(now, sent, is_persistent_congestion, lost_bytes);
        self.state.on_congestion_event(
            now,
            self.inner.window(),
            is_persistent_congestion,
            lost_bytes,
        );
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.state.on_mtu_update(new_mtu);
        self.inner.on_mtu_update(new_mtu);
    }

    fn window(&self) -> u64 {
        self.effective_window()
    }

    fn metrics(&self) -> quinn::congestion::ControllerMetrics {
        let mut m = self.inner.metrics();
        m.congestion_window = self.effective_window();
        m
    }

    fn clone_box(&self) -> Box<dyn quinn::congestion::Controller> {
        Box::new(Self {
            inner: self.inner.clone_box(),
            state: self.state.clone(),
        })
    }

    fn initial_window(&self) -> u64 {
        DIRECT_QUIC_INITIAL_WINDOW_BYTES
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

#[cfg(test)]
fn build_transport_config() -> Arc<TransportConfig> {
    build_transport_config_with_rtc_floor(Arc::new(AtomicU64::new(0)))
}

fn build_transport_config_with_rtc_floor(rtc_cwnd_floor: Arc<AtomicU64>) -> Arc<TransportConfig> {
    let mut cfg = TransportConfig::default();
    cfg.initial_mtu(QUIC_RFC9000_MIN_UDP_PAYLOAD);
    cfg.min_mtu(QUIC_RFC9000_MIN_UDP_PAYLOAD);
    cfg.mtu_discovery_config(None);
    // Use `DelayBoundedBbr` on direct/TUN/VPN sockets (`quinn` BBRv1 + O(1) `DelayBoundState`):
    // - Immune to non-congestive 5% random WAN loss + reordering (no Mathis's Law collapse).
    // - Caps `cwnd` (`4 MiB` LAN / `1 MiB` WAN) and trims zero-loss DERP/TUN bufferbloat smoothly.
    // - Keeps `iroh` P2P (`p2p.rs`) on `P2pDelayBoundedCubic` to avoid `noq-proto` BBRv3's 4 KiB bug.
    cfg.congestion_controller_factory(Arc::new(DelayBoundedBbrConfig::with_rtc_cwnd_floor(
        rtc_cwnd_floor,
    )));
    cfg.initial_rtt(QUIC_INITIAL_RTT);
    cfg.send_window(QUIC_SEND_WINDOW_BYTES);
    cfg.receive_window(quinn::VarInt::from_u32(QUIC_RECEIVE_WINDOW_BYTES));
    cfg.stream_receive_window(quinn::VarInt::from_u32(QUIC_STREAM_RECEIVE_WINDOW_BYTES));
    cfg.keep_alive_interval(Some(Duration::from_secs(5)));
    if let Ok(timeout) = IdleTimeout::try_from(Duration::from_secs(20)) {
        cfg.max_idle_timeout(Some(timeout));
    }
    cfg.datagram_receive_buffer_size(Some(QUIC_DATAGRAM_BUFFER_BYTES));
    cfg.datagram_send_buffer_size(QUIC_DATAGRAM_BUFFER_BYTES);
    cfg.max_concurrent_uni_streams(512u32.into());
    cfg.max_concurrent_bidi_streams(16u32.into());
    Arc::new(cfg)
}

/// Reads exactly `target_len - out.len()` bytes incrementally in bounded chunks without ever
/// pre-allocating `target_len` upfront (0 heap bytes allocated if peer stalls or EOFs early).
/// Uses a heap-allocated bounded scratch buffer (`<= 16 KiB`) so awaiting this function inside
/// `VelaSession`'s uni-stream demuxer never bloats hot-path `VideoFrame`/`AudioFrame` futures.
async fn read_exact_into_incremental(
    recv: &mut QuicRecvStream,
    out: &mut Vec<u8>,
    target_len: usize,
) -> Result<(), TransportError> {
    let remaining = target_len.saturating_sub(out.len());
    if remaining == 0 {
        return Ok(());
    }
    let mut chunk = vec![0u8; remaining.min(INCREMENTAL_READ_CHUNK_BYTES)];
    while out.len() < target_len {
        let want = (target_len - out.len()).min(chunk.len());
        match recv.read(&mut chunk[..want]).await? {
            Some(0) | None => {
                return Err(TransportError::Read(quinn::ReadExactError::FinishedEarly(
                    out.len(),
                )));
            }
            Some(n) => {
                let needed = out.len() + n;
                if needed > out.capacity() {
                    let grown = out.capacity().saturating_mul(2).max(needed).min(target_len);
                    out.reserve_exact(grown - out.len());
                }
                out.extend_from_slice(&chunk[..n]);
            }
        }
    }
    Ok(())
}

/// Cancel-safe incremental length-prefixed Stream-0 control frame reader.
///
/// Persists partial 4-byte length prefix and body bytes inside `VelaSession`'s `ctrl_recv` guard
/// so cancelling `VelaSession::recv_control()` inside `tokio::select!` or `tokio::time::timeout`
/// mid-header or mid-body never loses bytes or desynchronizes Stream-0 framing, while growing
/// `body` incrementally in bounded chunks (zero upfront multi-MiB allocation on declared length).
struct ControlFrameReader {
    recv: QuicRecvStream,
    len_buf: [u8; 4],
    len_filled: usize,
    body: Vec<u8>,
    body_filled: usize,
}

impl ControlFrameReader {
    fn new(recv: QuicRecvStream) -> Self {
        Self {
            recv,
            len_buf: [0u8; 4],
            len_filled: 0,
            body: Vec::new(),
            body_filled: 0,
        }
    }

    fn into_inner(self) -> QuicRecvStream {
        self.recv
    }

    fn reset_frame_state(&mut self) {
        self.len_filled = 0;
        self.body_filled = 0;
        // Release oversized temporary buffers (e.g. large clipboard pushes) after decoding so
        // steady-state sessions do not retain large allocations indefinitely.
        if self.body.capacity() > 64 * 1024 {
            self.body = Vec::new();
        } else {
            self.body.clear();
        }
    }

    fn eof_error(&self, bytes_read: usize) -> TransportError {
        match &self.recv {
            QuicRecvStream::Direct(_) => {
                TransportError::Read(quinn::ReadExactError::FinishedEarly(bytes_read))
            }
            QuicRecvStream::P2p(_) => TransportError::P2p("control stream finished early".into()),
        }
    }

    async fn read_frame(&mut self) -> Result<ControlMessage, TransportError> {
        self.read_frame_bounded(MAX_CONTROL_MSG_BYTES, false).await
    }

    async fn read_preauth_hello_frame(&mut self) -> Result<ControlMessage, TransportError> {
        self.read_frame_bounded(MAX_PREAUTH_HELLO_BYTES, true).await
    }

    async fn read_frame_bounded(
        &mut self,
        max_bytes: usize,
        require_hello_discriminant: bool,
    ) -> Result<ControlMessage, TransportError> {
        while self.len_filled < 4 {
            match self
                .recv
                .read_control_chunk(&mut self.len_buf[self.len_filled..])
                .await?
            {
                Some(0) => continue,
                Some(n) => self.len_filled += n,
                None => return Err(self.eof_error(self.len_filled)),
            }
        }

        let len = u32::from_be_bytes(self.len_buf) as usize;
        if len > max_bytes {
            self.reset_frame_state();
            return Err(TransportError::Protocol(
                vela_protocol::ProtocolError::MessageTooLarge(len),
            ));
        }

        if require_hello_discriminant {
            if len == 0 {
                self.reset_frame_state();
                return Err(TransportError::Unauthorized(
                    "empty pre-auth control frame".into(),
                ));
            }
            if self.body_filled == 0 {
                // Verify leading postcard enum discriminant == 0 (`ControlMessage::Hello`) BEFORE
                // allocating/reading the remaining body or running full deserialization.
                let mut first = [0u8; 1];
                loop {
                    match self.recv.read_control_chunk(&mut first).await? {
                        Some(0) => continue,
                        Some(_) => break,
                        None => return Err(self.eof_error(0)),
                    }
                }
                if first[0] != 0 {
                    self.reset_frame_state();
                    return Err(TransportError::Unauthorized(format!(
                        "pre-auth control frame must be Hello (discriminant 0), got 0x{:02x}",
                        first[0]
                    )));
                }
                self.body.resize(1, 0);
                self.body[0] = first[0];
                self.body_filled = 1;
            }
        }

        while self.body_filled < len {
            let target = (self.body_filled + INCREMENTAL_READ_CHUNK_BYTES).min(len);
            if self.body.len() < target {
                self.body.resize(target, 0);
            }
            match self
                .recv
                .read_control_chunk(&mut self.body[self.body_filled..target])
                .await?
            {
                Some(0) => continue,
                Some(n) => self.body_filled += n,
                None => return Err(self.eof_error(self.body_filled)),
            }
        }

        let res = decode_control(&self.body[..len]);
        self.reset_frame_state();
        Ok(res?)
    }
}

struct AcceptPipeline {
    ready_rx: Mutex<mpsc::Receiver<VelaSession>>,
    pump_task: tokio::task::AbortHandle,
}

struct ActiveServerConnection {
    peer_auth_id: Option<String>,
    peer_ed25519_pubkey: Option<String>,
    conn: QuicConn,
}

pub struct VelaServer {
    endpoint: Endpoint,
    identity: HostIdentity,
    auth: Arc<HostAuthManager>,
    active_connections: Arc<std::sync::Mutex<Vec<ActiveServerConnection>>>,
    p2p_endpoint: Option<iroh::Endpoint>,
    p2p_runtime: Option<tokio::runtime::Handle>,
    usb_bridge: Option<UsbBridgeServer>,
    closed: Arc<AtomicBool>,
    shutdown: Arc<Notify>,
    accept_pipeline: std::sync::Mutex<Option<Arc<AcceptPipeline>>>,
    rtc_cwnd_floor: Arc<AtomicU64>,
}

async fn accept_incoming_pair(
    endpoint: &Endpoint,
    p2p_endpoint: Option<&iroh::Endpoint>,
    auth: &Arc<HostAuthManager>,
    active_connections: &Arc<std::sync::Mutex<Vec<ActiveServerConnection>>>,
    rtc_cwnd_floor: &Arc<AtomicU64>,
    usb_bridge_peers: Option<&UsbBridgePeerTracker>,
) -> Option<IncomingClient> {
    let auth = auth.clone();
    let active_connections = active_connections.clone();
    let rtc_cwnd_floor = rtc_cwnd_floor.clone();
    let usb_bridge_peers = usb_bridge_peers.cloned();
    if let Some(p2p_ep) = p2p_endpoint {
        tokio::select! {
            direct = endpoint.accept() => direct.map(|inc| IncomingClient {
                kind: IncomingKind::Direct(inc),
                auth,
                active_connections,
                rtc_cwnd_floor,
                usb_bridge_peers,
            }),
            p2p_inc = p2p_ep.accept() => match p2p_inc {
                Some(inc) => Some(IncomingClient {
                    kind: IncomingKind::P2p(inc),
                    auth,
                    active_connections,
                    rtc_cwnd_floor,
                    usb_bridge_peers,
                }),
                None => endpoint.accept().await.map(|inc| IncomingClient {
                    kind: IncomingKind::Direct(inc),
                    auth,
                    active_connections,
                    rtc_cwnd_floor,
                    usb_bridge_peers,
                }),
            },
        }
    } else {
        endpoint.accept().await.map(|inc| IncomingClient {
            kind: IncomingKind::Direct(inc),
            auth,
            active_connections,
            rtc_cwnd_floor,
            usb_bridge_peers,
        })
    }
}

enum IncomingKind {
    Direct(quinn::Incoming),
    P2p(iroh::endpoint::Incoming),
}

/// Pending QUIC incoming client connection awaiting TLS + Stream-0 + mutual auth verification.
pub struct IncomingClient {
    kind: IncomingKind,
    auth: Arc<HostAuthManager>,
    active_connections: Arc<std::sync::Mutex<Vec<ActiveServerConnection>>>,
    rtc_cwnd_floor: Arc<AtomicU64>,
    usb_bridge_peers: Option<UsbBridgePeerTracker>,
}

const HANDSHAKE_WARN_RATE_LIMIT: Duration = Duration::from_secs(60);
const HANDSHAKE_NOISE_TRACKER_MAX_ENTRIES: usize = 256;

/// Returns `true` for stray RFC 9001 Initial AEAD decryption failures (`"authentication failed"`)
/// caused by non-Vela UDP scanners / stale NAT packets hitting the iroh/QUIC UDP port before
/// TLS handshake establishment.
fn is_rfc9001_initial_aead_noise(err_msg: &str) -> bool {
    err_msg
        .to_ascii_lowercase()
        .contains("authentication failed")
}

#[derive(Default)]
struct HandshakeNoiseTracker {
    initial_aead_counts: BTreeMap<String, u64>,
    warn_state: BTreeMap<String, (Instant, u64)>,
}

impl HandshakeNoiseTracker {
    fn record_initial_aead_noise(&mut self, remote_key: &str) -> u64 {
        if !self.initial_aead_counts.contains_key(remote_key)
            && self.initial_aead_counts.len() >= HANDSHAKE_NOISE_TRACKER_MAX_ENTRIES
        {
            self.initial_aead_counts.clear();
        }
        let entry = self
            .initial_aead_counts
            .entry(remote_key.to_owned())
            .or_insert(0);
        *entry = entry.saturating_add(1);
        *entry
    }

    /// Returns `Some(suppressed_since_last_warn)` when a `WARN` should be emitted for `remote_key`,
    /// or `None` when suppressed inside the 60s per-IP rate-limit window.
    fn check_warn_rate_limit(&mut self, remote_key: &str, now: Instant) -> Option<u64> {
        if !self.warn_state.contains_key(remote_key)
            && self.warn_state.len() >= HANDSHAKE_NOISE_TRACKER_MAX_ENTRIES
        {
            self.warn_state.retain(|_, (ts, _)| {
                now.saturating_duration_since(*ts) < HANDSHAKE_WARN_RATE_LIMIT
            });
            if self.warn_state.len() >= HANDSHAKE_NOISE_TRACKER_MAX_ENTRIES {
                self.warn_state.clear();
            }
        }
        if let Some((last_warn, suppressed)) = self.warn_state.get_mut(remote_key) {
            if now.saturating_duration_since(*last_warn) < HANDSHAKE_WARN_RATE_LIMIT {
                *suppressed = suppressed.saturating_add(1);
                return None;
            }
            let prev_suppressed = *suppressed;
            *last_warn = now;
            *suppressed = 0;
            return Some(prev_suppressed);
        }
        self.warn_state.insert(remote_key.to_owned(), (now, 0));
        Some(0)
    }
}

fn incoming_p2p_remote_key(remote: &iroh::endpoint::IncomingAddr) -> String {
    match remote {
        iroh::endpoint::IncomingAddr::Ip(addr) => normalize_mapped_v4(*addr).ip().to_string(),
        iroh::endpoint::IncomingAddr::Relay { url, endpoint_id } => {
            format!("relay:{url}:{endpoint_id}")
        }
        other => format!("{other:?}"),
    }
}

impl IncomingClient {
    fn remote_log_info(&self) -> (String, String) {
        match &self.kind {
            IncomingKind::Direct(inc) => {
                let addr = normalize_mapped_v4(inc.remote_address());
                (addr.ip().to_string(), addr.to_string())
            }
            IncomingKind::P2p(inc) => {
                let remote = inc.remote_addr();
                (incoming_p2p_remote_key(&remote), format!("{remote:?}"))
            }
        }
    }

    /// Completes the QUIC/TLS handshake, opens Stream-0, and enforces host mutual peer
    /// authentication BEFORE constructing `VelaSession` or spawning any media/input demuxers.
    /// Bounded by a 10-second handshake timeout so stalled/aborted peers never leak tasks.
    pub async fn accept(self) -> Result<VelaSession, TransportError> {
        let conn = match self.kind {
            IncomingKind::Direct(inc) => {
                let c = tokio::time::timeout(Duration::from_secs(10), inc)
                    .await
                    .map_err(|_| {
                        TransportError::Tls("incoming QUIC handshake timed out".into())
                    })??;
                QuicConn::Direct {
                    conn: c,
                    client_endpoint: None,
                }
            }
            IncomingKind::P2p(inc) => {
                let remote = inc.remote_addr();
                let accepting = inc.accept().map_err(|e| {
                    TransportError::P2p(format!(
                        "incoming P2P pre-handshake failed (remote={remote:?}): {e}"
                    ))
                })?;
                let c = tokio::time::timeout(Duration::from_secs(10), accepting)
                    .await
                    .map_err(|_| {
                        TransportError::P2p(format!(
                            "incoming P2P handshake timed out (remote={remote:?})"
                        ))
                    })?
                    .map_err(|e| {
                        TransportError::P2p(format!(
                            "incoming P2P handshake failed (remote={remote:?}): {e}"
                        ))
                    })?;
                QuicConn::P2p {
                    conn: c,
                    owned_endpoint: None,
                }
            }
        };
        let (ctrl_send, ctrl_recv) =
            match tokio::time::timeout(Duration::from_secs(10), conn.accept_bi()).await {
                Ok(Ok(pair)) => pair,
                Ok(Err(e)) => {
                    conn.close();
                    return Err(e);
                }
                Err(_) => {
                    conn.close();
                    return Err(TransportError::Tls(
                        "incoming control stream timed out".into(),
                    ));
                }
            };
        let mut ctrl_reader = ControlFrameReader::new(ctrl_recv);

        let peer_auth_id = conn.peer_auth_id();
        let peer_ed25519_pubkey = conn.peer_ed25519_pubkey_hex();
        let mut prefetched_control: Option<ControlMessage> = None;

        if self.auth.is_enforced() {
            let Some(ref peer_id) = peer_auth_id else {
                tracing::warn!(
                    "Rejecting peer with no mTLS client certificate (legacy v0.3 client? upgrade client to Vela v0.5+)"
                );
                conn.close_with_code(401, b"client_upgrade_required_v0_5");
                return Err(TransportError::Unauthorized(
                    "peer presented no verifiable cryptographic identity (client upgrade to Vela v0.5+ required)".into(),
                ));
            };
            if self
                .auth
                .is_authorized_identity(peer_id, peer_ed25519_pubkey.as_deref())
            {
                // Auto-backfill unified Ed25519 public key onto legacy `tls:<fp>` records so
                // already-paired devices seamlessly roam between LAN/Tailscale and iroh P2P.
                if let Some(ref pk) = peer_ed25519_pubkey {
                    let _ = self.auth.backfill_ed25519_pubkey(peer_id, pk);
                }
            } else {
                // Peer is not yet enrolled: require the very first control frame to be a bounded
                // `Hello` (<= 16 KiB, leading postcard discriminant == 0) carrying a valid host
                // `pairing_token` BEFORE admitting the session.
                let first_msg = match tokio::time::timeout(
                    Duration::from_secs(5),
                    ctrl_reader.read_preauth_hello_frame(),
                )
                .await
                {
                    Ok(Ok(msg)) => msg,
                    Ok(Err(e)) => {
                        conn.close_with_code(401, b"auth_read_failed");
                        return Err(TransportError::Unauthorized(format!(
                            "failed reading pairing Hello: {e}"
                        )));
                    }
                    Err(_) => {
                        conn.close_with_code(401, b"auth_timeout");
                        return Err(TransportError::Unauthorized(
                            "timed out waiting for Hello pairing_token".into(),
                        ));
                    }
                };

                let enrolled = match &first_msg {
                    ControlMessage::Hello {
                        pairing_token: Some(token),
                        client_id,
                        client_name,
                        ..
                    } => match self.auth.verify_token_and_enroll_with_pubkey(
                        peer_id,
                        peer_ed25519_pubkey.as_deref(),
                        token,
                        client_id.clone(),
                        Some(client_name.clone()),
                    ) {
                        Ok(true) => true,
                        Ok(false) => false,
                        Err(err) => {
                            tracing::warn!(
                                "Rejecting pairing enrollment for peer {peer_id}: atomic persistence/RNG failed ({err})"
                            );
                            conn.close_with_code(401, b"unauthorized");
                            return Err(TransportError::Unauthorized(format!(
                                "peer {peer_id} enrollment rejected"
                            )));
                        }
                    },
                    _ => false,
                };

                if !enrolled {
                    conn.close_with_code(401, b"unauthorized");
                    return Err(TransportError::Unauthorized(format!(
                        "peer {peer_id} not authorized and did not provide a valid pairing_token"
                    )));
                }
                prefetched_control = Some(first_msg);
            }
        }

        // Track this server connection for atomic revocation while pruning closed handles so
        // memory stays strictly bounded with zero hot-path overhead.
        {
            let mut guard = self
                .active_connections
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.retain(|entry| !entry.conn.is_closed());
            guard.push(ActiveServerConnection {
                peer_auth_id: peer_auth_id.clone(),
                peer_ed25519_pubkey: peer_ed25519_pubkey.clone(),
                conn: conn.clone(),
            });
        }
        // Close any sub-millisecond TOCTOU window where revocation happened between auth check and
        // registry insertion.
        if self.auth.is_enforced()
            && let Some(ref peer_id) = peer_auth_id
            && !self
                .auth
                .is_authorized_identity(peer_id, peer_ed25519_pubkey.as_deref())
        {
            conn.close_with_code(401, b"revoked");
            return Err(TransportError::Unauthorized(format!(
                "peer {peer_id} was revoked during handshake"
            )));
        }

        let is_direct = matches!(conn, QuicConn::Direct { .. });
        let accepted_usb_bridge_tracker = if is_direct {
            let peer = conn.remote_address();
            self.usb_bridge_peers
                .clone()
                .filter(|tracker| tracker.contains(peer))
        } else {
            None
        };
        let mut session = VelaSession::new(
            conn,
            ctrl_send,
            ctrl_reader.into_inner(),
            prefetched_control,
            peer_auth_id,
            self.rtc_cwnd_floor,
        );
        session.server_usb_bridge_peers = accepted_usb_bridge_tracker;
        Ok(session)
    }
}

impl VelaServer {
    pub fn bind(bind_addr: SocketAddr, cert_dir: Option<&Path>) -> Result<Self, TransportError> {
        // Real persistent hosts (`cert_dir.is_some()`) enforce mutual auth by default;
        // ephemeral loopback servers (`cert_dir.is_none()`) start unenforced for ergonomic unit tests
        // and can enable enforcement anytime via `set_auth_enforced(true)`.
        Self::bind_with_auth_policy(bind_addr, cert_dir, cert_dir.is_some())
    }

    pub fn bind_with_auth_policy(
        bind_addr: SocketAddr,
        cert_dir: Option<&Path>,
        auth_enforced: bool,
    ) -> Result<Self, TransportError> {
        let auth = Arc::new(HostAuthManager::new(cert_dir, auth_enforced)?);
        Self::bind_with_auth_manager(bind_addr, cert_dir, auth)
    }

    pub fn bind_with_auth_manager(
        bind_addr: SocketAddr,
        cert_dir: Option<&Path>,
        auth: Arc<HostAuthManager>,
    ) -> Result<Self, TransportError> {
        tls::install_crypto_provider();
        let identity = match cert_dir {
            Some(dir) => HostIdentity::load_or_generate(dir)?,
            None => HostIdentity::generate_ephemeral()?,
        };
        let rtc_cwnd_floor = Arc::new(AtomicU64::new(0));
        let mut server_config = tls::build_server_config(&identity)?;
        server_config.transport_config(build_transport_config_with_rtc_floor(
            rtc_cwnd_floor.clone(),
        ));

        let (udp_sock, is_dual_stack_v6) = create_server_udp_socket(bind_addr)?;
        let endpoint = Endpoint::new(
            EndpointConfig::default(),
            Some(server_config),
            udp_sock,
            Arc::new(quinn::TokioRuntime),
        )?;
        let usb_bridge = endpoint.local_addr().ok().and_then(|udp_addr| {
            // Production servers (non-zero port) bind DEFAULT_USB_BRIDGE_PORT (47891) best-effort;
            // ephemeral test servers (port 0) bind an ephemeral loopback port to avoid collisions.
            let tcp_port = if bind_addr.port() == 0 {
                0
            } else {
                DEFAULT_USB_BRIDGE_PORT
            };
            // On dual-stack `[::]:port` (`IPV6_V6ONLY = false`), forward the loopback USB bridge
            // to `127.0.0.1:port` (which `normalize_mapped_v4` presents as `127.0.0.1:<ephemeral>`
            // on the server), while `UsbBridgeServer::bind` also natively handles `[::]:port`.
            let target_udp = if is_dual_stack_v6 && udp_addr.ip().is_unspecified() {
                SocketAddr::from((Ipv4Addr::LOCALHOST, udp_addr.port()))
            } else {
                udp_addr
            };
            UsbBridgeServer::bind(tcp_port, target_udp).ok()
        });
        Ok(Self {
            endpoint,
            identity,
            auth,
            active_connections: Arc::new(std::sync::Mutex::new(Vec::new())),
            p2p_endpoint: None,
            p2p_runtime: tokio::runtime::Handle::try_current().ok(),
            usb_bridge,
            closed: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(Notify::new()),
            accept_pipeline: std::sync::Mutex::new(None),
            rtc_cwnd_floor,
        })
    }

    /// Binds both the direct `quinn` QUIC listener and (when `p2p_enabled`) an `iroh` P2P endpoint.
    pub async fn bind_with_p2p(
        bind_addr: SocketAddr,
        cert_dir: Option<&Path>,
        p2p_enabled: bool,
        custom_relay_url: Option<&str>,
    ) -> Result<Self, TransportError> {
        let mut server = Self::bind(bind_addr, cert_dir)?;
        if p2p_enabled {
            match p2p::bind_p2p_server_with_rtc_floor(
                cert_dir,
                custom_relay_url,
                server.rtc_cwnd_floor.clone(),
            )
            .await
            {
                Ok(p2p_ep) => {
                    server.p2p_endpoint = Some(p2p_ep);
                    server.p2p_runtime = tokio::runtime::Handle::try_current().ok();
                }
                Err(e) => {
                    server.close();
                    return Err(e);
                }
            }
        }
        Ok(server)
    }

    pub fn auth(&self) -> &Arc<HostAuthManager> {
        &self.auth
    }

    pub fn active_pairing_token(&self) -> Option<String> {
        self.auth.active_pairing_token()
    }

    pub fn pairing_token(&self) -> String {
        self.auth.pairing_token()
    }

    pub fn rotate_pairing_token(&self) -> Result<String, TransportError> {
        self.auth.rotate_pairing_token()
    }

    pub fn authorized_peer_count(&self) -> usize {
        self.auth.authorized_peer_count()
    }

    pub fn authorized_peers(&self) -> Vec<AuthorizedClientRecord> {
        self.auth.authorized_peers()
    }

    pub fn peer_permission_tier(&self, peer_id: &str) -> ClientPermissionTier {
        self.auth.permission_tier(peer_id)
    }

    pub fn set_peer_permission_tier(
        &self,
        peer_id: &str,
        tier: ClientPermissionTier,
    ) -> Result<bool, TransportError> {
        self.auth.set_permission_tier(peer_id, tier)
    }

    pub fn revoke_authorized_peer(&self, peer_id: &str) -> Result<bool, TransportError> {
        // Capture any unified Ed25519 public key linked to `peer_id` BEFORE removing the record so
        // revoking a `tls:<fp>` record also closes any active `p2p:<pk>` or roamed session for the
        // same cryptographic device identity.
        let target_pk = self
            .auth
            .authorized_peers()
            .into_iter()
            .find(|rec| rec.peer_id == peer_id)
            .and_then(|rec| rec.ed25519_pubkey)
            .or_else(|| {
                peer_id
                    .strip_prefix("p2p:")
                    .map(|s| s.trim().to_ascii_lowercase())
            });
        let removed = self.auth.revoke_peer(peer_id)?;
        let to_close: Vec<QuicConn> = {
            let mut guard = self
                .active_connections
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut matched = Vec::new();
            guard.retain(|entry| {
                if entry.conn.is_closed() {
                    return false;
                }
                let matches_id = entry.peer_auth_id.as_deref() == Some(peer_id);
                let matches_pk = target_pk.is_some()
                    && entry.peer_ed25519_pubkey.as_deref() == target_pk.as_deref();
                if matches_id || matches_pk {
                    matched.push(entry.conn.clone());
                    false
                } else {
                    true
                }
            });
            matched
        };
        for conn in to_close {
            conn.close_with_code(401, b"revoked");
        }
        Ok(removed)
    }

    pub fn revoke_all_authorized_peers_and_rotate(
        &self,
    ) -> Result<(usize, String), TransportError> {
        let res = self.auth.revoke_all_peers_and_rotate()?;
        let to_close: Vec<ActiveServerConnection> = {
            let mut guard = self
                .active_connections
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        for entry in to_close {
            if !entry.conn.is_closed() {
                entry.conn.close_with_code(401, b"revoked");
            }
        }
        Ok(res)
    }

    pub fn is_auth_enforced(&self) -> bool {
        self.auth.is_enforced()
    }

    pub fn set_auth_enforced(&self, enforced: bool) {
        self.auth.set_enforced(enforced);
    }

    pub fn local_addr(&self) -> Result<SocketAddr, TransportError> {
        Ok(self.endpoint.local_addr()?)
    }

    pub fn fingerprint_hex(&self) -> String {
        format_fingerprint_hex(&self.identity.fingerprint)
    }

    /// Returns the server's `iroh` P2P EndpointId string when P2P is enabled.
    pub fn p2p_endpoint_id(&self) -> Option<String> {
        self.p2p_endpoint.as_ref().map(|ep| ep.id().to_string())
    }

    /// Returns the loopback TCP port bound by the USB-C wired bridge, if active.
    pub fn usb_bridge_port(&self) -> Option<u16> {
        self.usb_bridge.as_ref().map(UsbBridgeServer::port)
    }

    /// Returns `true` iff `peer_addr` currently belongs to an active server-side USB bridge tunnel.
    pub fn is_active_usb_bridge_peer(&self, peer_addr: SocketAddr) -> bool {
        self.usb_bridge
            .as_ref()
            .is_some_and(|b| b.is_active_bridge_peer(peer_addr))
    }

    /// Returns `true` when the server is not closed and its accept pipeline task is currently alive.
    pub fn is_accept_loop_alive(&self) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        let guard = self
            .accept_pipeline
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.as_ref().is_some_and(|p| !p.pump_task.is_finished())
    }

    /// Returns the next raw incoming QUIC connection immediately without blocking on handshake.
    /// Races both direct `quinn` and `iroh` P2P endpoints when P2P is enabled.
    /// Returns `None` only when the server endpoint itself has been closed.
    pub async fn accept_incoming(&self) -> Option<IncomingClient> {
        let tracker = self.usb_bridge.as_ref().map(UsbBridgeServer::peer_tracker);
        accept_incoming_pair(
            &self.endpoint,
            self.p2p_endpoint.as_ref(),
            &self.auth,
            &self.active_connections,
            &self.rtc_cwnd_floor,
            tracker.as_ref(),
        )
        .await
    }

    fn get_or_init_accept_pipeline(&self) -> Arc<AcceptPipeline> {
        let mut guard = self
            .accept_pipeline
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.as_ref() {
            return existing.clone();
        }
        let (ready_tx, ready_rx) = mpsc::channel::<VelaSession>(MAX_CONCURRENT_PREAUTH_HANDSHAKES);
        let endpoint = self.endpoint.clone();
        let p2p_endpoint = self.p2p_endpoint.clone();
        let auth = self.auth.clone();
        let active_connections = self.active_connections.clone();
        let closed = self.closed.clone();
        let shutdown = self.shutdown.clone();
        let rtc_cwnd_floor = self.rtc_cwnd_floor.clone();
        let usb_bridge_peers = self.usb_bridge.as_ref().map(UsbBridgeServer::peer_tracker);

        let pump_handle = tokio::spawn(async move {
            let sem = Arc::new(tokio::sync::Semaphore::new(
                MAX_CONCURRENT_PREAUTH_HANDSHAKES,
            ));
            let noise_tracker = Arc::new(std::sync::Mutex::new(HandshakeNoiseTracker::default()));
            loop {
                let shutdown_notified = shutdown.notified();
                tokio::pin!(shutdown_notified);
                shutdown_notified.as_mut().enable();
                if closed.load(Ordering::Acquire) {
                    break;
                }
                let permit = tokio::select! {
                    biased;
                    _ = shutdown_notified.as_mut() => break,
                    res = sem.clone().acquire_owned() => match res {
                        Ok(p) => p,
                        Err(_) => break,
                    }
                };
                let incoming = tokio::select! {
                    biased;
                    _ = shutdown_notified.as_mut() => {
                        drop(permit);
                        break;
                    }
                    inc = accept_incoming_pair(
                        &endpoint,
                        p2p_endpoint.as_ref(),
                        &auth,
                        &active_connections,
                        &rtc_cwnd_floor,
                        usb_bridge_peers.as_ref(),
                    ) => match inc {
                        Some(inc) => inc,
                        None => {
                            drop(permit);
                            break;
                        }
                    }
                };
                let tx = ready_tx.clone();
                let task_shutdown = shutdown.clone();
                let task_closed = closed.clone();
                let task_noise = noise_tracker.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let n = task_shutdown.notified();
                    tokio::pin!(n);
                    n.as_mut().enable();
                    if task_closed.load(Ordering::Acquire) {
                        return;
                    }
                    let (remote_key, remote) = incoming.remote_log_info();
                    let session = tokio::select! {
                        biased;
                        _ = n.as_mut() => return,
                        res = incoming.accept() => match res {
                            Ok(s) => s,
                            Err(err) => {
                                let err_str = err.to_string();
                                if is_rfc9001_initial_aead_noise(&err_str) {
                                    let count = task_noise
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .record_initial_aead_noise(&remote_key);
                                    tracing::debug!(
                                        ?remote,
                                        count,
                                        "Ignored stray pre-handshake RFC 9001 Initial AEAD UDP packet: {err}"
                                    );
                                } else {
                                    let warn_suppressed = task_noise
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .check_warn_rate_limit(&remote_key, Instant::now());
                                    if let Some(suppressed) = warn_suppressed {
                                        tracing::warn!(
                                            ?remote,
                                            suppressed,
                                            "Incoming connection rejected/failed during handshake: {err}"
                                        );
                                    } else {
                                        tracing::debug!(
                                            ?remote,
                                            "Rate-limited incoming connection handshake failure: {err}"
                                        );
                                    }
                                }
                                return;
                            }
                        }
                    };
                    if task_closed.load(Ordering::Acquire) {
                        session.close();
                        return;
                    }
                    tokio::select! {
                        biased;
                        _ = n.as_mut() => {
                            session.close();
                        }
                        res = tx.reserve() => match res {
                            Ok(send_permit) => send_permit.send(session),
                            Err(_) => session.close(),
                        }
                    }
                });
            }
        });

        let pipeline = Arc::new(AcceptPipeline {
            ready_rx: Mutex::new(ready_rx),
            pump_task: pump_handle.abort_handle(),
        });
        *guard = Some(pipeline.clone());
        pipeline
    }

    /// Accepts the next fully-established client session, driving pre-auth handshakes concurrently
    /// behind a bounded semaphore (`MAX_CONCURRENT_PREAUTH_HANDSHAKES`) + channel so stalled or
    /// unauthorized peers can never head-of-line block valid clients.
    pub async fn accept(&self) -> Option<VelaSession> {
        let notified = self.shutdown.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        let pipeline = self.get_or_init_accept_pipeline();
        let mut rx = pipeline.ready_rx.lock().await;
        tokio::select! {
            biased;
            _ = notified => None,
            sess = rx.recv() => sess,
        }
    }

    /// The first QUIC close wins. Close the live sessions (including iroh) before
    /// waking the accept loop or letting session destructors send a generic "bye".
    fn begin_close(&self, reason: &[u8]) {
        self.closed.store(true, Ordering::SeqCst);
        let active = std::mem::take(
            &mut *self
                .active_connections
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        for entry in active {
            entry.conn.close_with_code(0, reason);
        }
        self.endpoint.close(0u32.into(), reason);
        self.shutdown.notify_waiters();
        if let Some(pipeline) = self
            .accept_pipeline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            pipeline.pump_task.abort();
        }
    }

    /// Keep the runtime and USB relay alive long enough to forward CONNECTION_CLOSE.
    /// This window is bounded and does not imply acknowledgement by the peer.
    pub async fn close_gracefully(&self, reason: &[u8]) {
        self.begin_close(reason);
        tokio::time::sleep(Duration::from_millis(80)).await;
        self.close_bridges();
    }

    pub fn close(&self) {
        self.begin_close(b"server shutdown");
        self.close_bridges();
    }

    fn close_bridges(&self) {
        if let Some(bridge) = &self.usb_bridge {
            bridge.close();
        }
        if let Some(p2p_ep) = &self.p2p_endpoint {
            close_p2p_endpoint(p2p_ep, self.p2p_runtime.as_ref());
        }
    }
}

impl Drop for VelaServer {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        self.shutdown.notify_waiters();
        if let Some(pipeline) = self
            .accept_pipeline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            pipeline.pump_task.abort();
        }
        if let Some(p2p_ep) = &self.p2p_endpoint {
            close_p2p_endpoint(p2p_ep, self.p2p_runtime.as_ref());
        }
    }
}

/// Happy Eyeballs concurrent QUIC race across multiple candidate addresses (e.g. LAN + Tailscale).
/// Uses standard OS sockets without fragile VPN interface heuristics, working transparently
/// across LAN, official Tailscale, FlClash TUN, WireGuard, and IPv6.
pub async fn connect_race(
    candidates: &[SocketAddr],
    pinned_fingerprint_hex: Option<&str>,
    connect_timeout: Duration,
) -> Result<(VelaSession, SocketAddr, String), TransportError> {
    if candidates.is_empty() {
        return Err(TransportError::AllEndpointsFailed(
            "no candidate addresses".into(),
        ));
    }
    tls::install_crypto_provider();
    let pinned = match pinned_fingerprint_hex {
        Some(hex) if !hex.trim().is_empty() => Some(
            parse_fingerprint_hex(hex)
                .map_err(|e| TransportError::Tls(format!("invalid pinned fingerprint: {e}")))?,
        ),
        _ => None,
    };

    let mut handles = Vec::with_capacity(candidates.len());
    let (tx, mut rx) = tokio::sync::mpsc::channel::<
        Result<(VelaSession, SocketAddr, String), String>,
    >(candidates.len());

    for (idx, &addr) in candidates.iter().enumerate() {
        let tx = tx.clone();
        handles.push(tokio::spawn(async move {
            // Slight stagger (120ms) gives LAN a head start while keeping Tailscale failover instant.
            if idx > 0 {
                tokio::time::sleep(Duration::from_millis(120 * idx as u64)).await;
            }
            let res = connect_single(addr, pinned, connect_timeout).await;
            let _ = tx.send(res.map_err(|e| format!("{addr}: {e}"))).await;
        }));
    }
    drop(tx);

    let mut errors = Vec::new();
    while let Some(res) = rx.recv().await {
        match res {
            Ok(winner) => {
                for h in handles {
                    h.abort();
                }
                return Ok(winner);
            }
            Err(err) => errors.push(err),
        }
    }
    Err(TransportError::AllEndpointsFailed(errors.join("; ")))
}

/// Priority policy for the USB-C wired ADB bridge (`127.0.0.1:47891`) during connection racing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum UsbTransportPriority {
    /// Default: dial USB ADB (`127.0.0.1:47891`) at `t = 0ms`; instant `<1ms` ECONNREFUSED
    /// wakes LAN (`+60ms` cap), Tailscale (`+140ms`), and P2P (`+350ms`).
    #[default]
    PreferUsb,
    /// Strictly dial ONLY the USB ADB bridge (`127.0.0.1:47891`); never touch LAN/Tailscale/P2P.
    UsbOnly,
    /// Prefer native UDP LAN at `t = 0ms`, starting USB ADB at `+100ms` (or immediately on LAN fail).
    PreferLan,
}

/// 4-tier Happy Eyeballs concurrent QUIC race across USB-C wired bridge, LAN, Tailscale/secondary
/// IPs, and pure-Rust `iroh` P2P NAT traversal (default [`UsbTransportPriority::PreferUsb`]):
/// - `t = 0ms`: `127.0.0.1:47891` USB-C wired bridge (`adb reverse`); instant `ECONNREFUSED` when
///   unplugged wakes Tier 1 immediately. Returns `connected_label = "usb:wired"` when it wins.
/// - `t = +60ms` (or immediate on USB fail): `candidates[0]` (LAN mDNS)
/// - `t = +140ms..260ms`: `candidates[1..]` (Tailscale / secondary IPs)
/// - `t = +350ms`: `iroh` P2P dial (only when `p2p_enabled && p2p_endpoint_id` is non-empty;
///   wakes early when both USB and all higher-priority direct candidates fail).
///
/// Returns `(VelaSession, connected_label, observed_fingerprint_hex)`.
pub async fn connect_race_with_p2p(
    candidates: &[SocketAddr],
    pinned_fp: Option<&str>,
    p2p_endpoint_id: Option<&str>,
    p2p_enabled: bool,
    custom_relay_url: Option<&str>,
    connect_timeout: Duration,
) -> Result<(VelaSession, String, String), TransportError> {
    connect_race_with_options(
        candidates,
        pinned_fp,
        p2p_endpoint_id,
        p2p_enabled,
        custom_relay_url,
        Some(DEFAULT_USB_BRIDGE_PORT),
        UsbTransportPriority::PreferUsb,
        connect_timeout,
    )
    .await
}

/// Parses an optional pinned TLS SHA-256 fingerprint while self-healing legacy v0.6.2 saved-host
/// entries whose `fingerprint` field was accidentally overwritten with an `iroh` P2P peer ID
/// (`"p2p:<64-hex>"` or colon-stripped `"p2p<64-hex>"` = 67 chars).
///
/// Returns `(pinned_tls_sha256, recovered_p2p_endpoint_id)`.
fn parse_pinned_tls_or_legacy_p2p(
    raw: Option<&str>,
) -> Result<(Option<[u8; 32]>, Option<String>), TransportError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((None, None));
    };
    let lower = trimmed.to_ascii_lowercase();
    let legacy_p2p_suffix = lower
        .strip_prefix("p2p:")
        .or_else(|| lower.strip_prefix("p2p"));
    if let Some(suffix) = legacy_p2p_suffix {
        let clean: String = suffix
            .chars()
            .filter(|c| !c.is_whitespace() && *c != ':')
            .collect();
        if clean.len() == 64 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok((None, Some(clean)));
        }
    }
    let fp = parse_fingerprint_hex(trimmed)
        .map_err(|e| TransportError::Tls(format!("invalid pinned fingerprint: {e}")))?;
    Ok((Some(fp), None))
}

/// Same as `connect_race_with_p2p`, with configurable USB-C bridge port (useful for testing
/// and desktop clients that must disable local USB ADB bridge dialing via `None`).
pub async fn connect_race_with_p2p_and_usb(
    candidates: &[SocketAddr],
    pinned_fp: Option<&str>,
    p2p_endpoint_id: Option<&str>,
    p2p_enabled: bool,
    custom_relay_url: Option<&str>,
    usb_bridge_port: Option<u16>,
    connect_timeout: Duration,
) -> Result<(VelaSession, String, String), TransportError> {
    connect_race_with_options(
        candidates,
        pinned_fp,
        p2p_endpoint_id,
        p2p_enabled,
        custom_relay_url,
        usb_bridge_port,
        UsbTransportPriority::PreferUsb,
        connect_timeout,
    )
    .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectCandidateTier {
    Lan,
    Tailscale,
    GlobalWan,
}

pub(crate) fn classify_direct_candidate_tier(addr: SocketAddr) -> DirectCandidateTier {
    match addr.ip() {
        std::net::IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            if v4.is_private() || v4.is_link_local() || v4.is_loopback() {
                DirectCandidateTier::Lan
            } else if a == 100 && (64..=127).contains(&b) {
                DirectCandidateTier::Tailscale
            } else {
                DirectCandidateTier::GlobalWan
            }
        }
        std::net::IpAddr::V6(v6) => {
            let segs = v6.segments();
            if segs[0] == 0xfd7a && segs[1] == 0x115c && segs[2] == 0xa1e0 {
                DirectCandidateTier::Tailscale
            } else if v6.is_loopback()
                || (segs[0] & 0xffc0) == 0xfe80
                || (segs[0] & 0xfe00) == 0xfc00
            {
                DirectCandidateTier::Lan
            } else {
                DirectCandidateTier::GlobalWan
            }
        }
    }
}

pub(crate) fn direct_candidate_launch_delay(
    tier: DirectCandidateTier,
    has_lan: bool,
    has_tailscale: bool,
    tier_index: usize,
) -> Duration {
    match tier {
        DirectCandidateTier::Lan => Duration::from_millis((20 * tier_index as u64).min(60)),
        DirectCandidateTier::Tailscale => {
            let base = if has_lan { 80 } else { 0 };
            Duration::from_millis(base + (20 * tier_index as u64).min(40))
        }
        DirectCandidateTier::GlobalWan => {
            // When Tailscale is also configured, give Tailscale a tiny 40ms edge so a VPN/FlClash
            // proxied public IPv6 route never beats a direct Tailscale tunnel; when Tailscale is
            // absent (zero-VPN pure 5G), launch public IPv6 immediately alongside Tier 2.
            let base = match (has_lan, has_tailscale) {
                (true, true) => 120,
                (true, false) => 80,
                (false, true) => 40,
                (false, false) => 0,
            };
            Duration::from_millis(base + (20 * tier_index as u64).min(40))
        }
    }
}

/// Grace window allowing an in-flight Direct (LAN / Tailscale / Global IPv6) or USB handshake to
/// finish before yielding to an already-connected `p2p:relay:*` fallback (wakes in <1ms if all
/// direct/USB attempts fail early; `p2p:direct:*` hole-punched paths still win immediately when
/// no LAN candidate is still pending).
pub(crate) const RELAY_WINNER_DIRECT_GRACE: Duration = Duration::from_millis(600);

/// Bounded grace window allowing an in-flight `DirectCandidateTier::Lan` handshake (e.g. Wi-Fi
/// ARP + 2-RTT mTLS) to finish before yielding to an already-connected non-LAN candidate
/// (`Tailscale`, `GlobalWan`, or `p2p:direct:*`). Wakes in `<1ms` if all LAN candidates fail early.
pub(crate) const LAN_WINNER_GRACE: Duration = Duration::from_millis(150);

fn is_lan_or_usb_winner_label(label: &str) -> bool {
    if label.starts_with("usb:") {
        return true;
    }
    label
        .parse::<SocketAddr>()
        .is_ok_and(|addr| classify_direct_candidate_tier(addr) == DirectCandidateTier::Lan)
}

pub(crate) async fn collect_happy_eyeballs_winner<S>(
    rx: &mut mpsc::Receiver<Result<(S, String, String), String>>,
    usb_failed_rx: &watch::Receiver<bool>,
    direct_failed_rx: &watch::Receiver<bool>,
    lan_failed_rx: &watch::Receiver<bool>,
    relay_grace: Duration,
    lan_grace: Duration,
    mut close_superseded: impl FnMut(S),
) -> Result<(S, String, String), Vec<String>> {
    let mut errors = Vec::new();
    let mut pending_relay: Option<(S, String, String)> = None;
    let mut relay_deadline: Option<tokio::time::Instant> = None;
    let mut pending_non_lan: Option<(S, String, String)> = None;
    let mut lan_deadline: Option<tokio::time::Instant> = None;
    let mut lan_watch = lan_failed_rx.clone();

    loop {
        if let Some(deadline) = lan_deadline {
            if *lan_failed_rx.borrow() {
                return Ok(pending_non_lan.take().expect("pending non-LAN present"));
            }
            tokio::select! {
                biased;
                maybe_res = rx.recv() => {
                    match maybe_res {
                        Some(Ok(winner)) => {
                            if is_lan_or_usb_winner_label(&winner.1) {
                                if let Some((old_sess, _, _)) = pending_non_lan.take() {
                                    close_superseded(old_sess);
                                }
                                return Ok(winner);
                            }
                            close_superseded(winner.0);
                        }
                        Some(Err(err)) => {
                            errors.push(err);
                            if *lan_failed_rx.borrow() {
                                return Ok(pending_non_lan.take().expect("pending non-LAN present"));
                            }
                        }
                        None => {
                            return Ok(pending_non_lan.take().expect("pending non-LAN present"));
                        }
                    }
                }
                _ = lan_watch.wait_for(|&done| done) => {
                    return Ok(pending_non_lan.take().expect("pending non-LAN present"));
                }
                _ = tokio::time::sleep_until(deadline) => {
                    return Ok(pending_non_lan.take().expect("pending non-LAN present"));
                }
            }
        } else if let Some(deadline) = relay_deadline {
            tokio::select! {
                biased;
                maybe_res = rx.recv() => {
                    match maybe_res {
                        Some(Ok(winner)) => {
                            if let Some((old_sess, _, _)) = pending_relay.take() {
                                close_superseded(old_sess);
                            }
                            relay_deadline = None;
                            let is_lan_or_usb = is_lan_or_usb_winner_label(&winner.1);
                            let lan_pending = !*lan_failed_rx.borrow();
                            if !is_lan_or_usb && lan_pending && !lan_grace.is_zero() {
                                pending_non_lan = Some(winner);
                                lan_deadline = Some(tokio::time::Instant::now() + lan_grace);
                            } else {
                                return Ok(winner);
                            }
                        }
                        Some(Err(err)) => {
                            errors.push(err);
                            if *usb_failed_rx.borrow() && *direct_failed_rx.borrow() {
                                return Ok(pending_relay.take().expect("pending relay present"));
                            }
                        }
                        None => {
                            return Ok(pending_relay.take().expect("pending relay present"));
                        }
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    return Ok(pending_relay.take().expect("pending relay present"));
                }
            }
        } else {
            match rx.recv().await {
                Some(Ok(winner)) => {
                    let is_relay = winner.1.starts_with("p2p:relay:");
                    let higher_pending = !*usb_failed_rx.borrow() || !*direct_failed_rx.borrow();
                    if is_relay && higher_pending && !relay_grace.is_zero() {
                        pending_relay = Some(winner);
                        relay_deadline = Some(tokio::time::Instant::now() + relay_grace);
                    } else if !is_relay
                        && !is_lan_or_usb_winner_label(&winner.1)
                        && !*lan_failed_rx.borrow()
                        && !lan_grace.is_zero()
                    {
                        pending_non_lan = Some(winner);
                        lan_deadline = Some(tokio::time::Instant::now() + lan_grace);
                    } else {
                        return Ok(winner);
                    }
                }
                Some(Err(err)) => errors.push(err),
                None => return Err(errors),
            }
        }
    }
}

pub(crate) fn p2p_launch_delay(
    has_direct: bool,
    has_tailscale: bool,
    use_usb: bool,
) -> Option<Duration> {
    if has_direct {
        // When a Tailscale endpoint (`100.64.0.0/10` / `fd7a:115c:a1e0::/48`) is configured, give
        // Tailscale / FlClash Concord `mesh.tailscale` a 1,200ms head start to finish cellular
        // DERP-to-WireGuard wake-up instead of letting an overseas `p2p:relay` abort it at +350ms
        // (if all direct/Tailscale candidates fail fast, `all_higher_failed` still wakes P2P in <1ms).
        if has_tailscale {
            Some(Duration::from_millis(1_200))
        } else {
            Some(Duration::from_millis(350))
        }
    } else if use_usb {
        Some(Duration::from_millis(60))
    } else {
        None
    }
}

/// Configurable Happy Eyeballs concurrent QUIC race with explicit [`UsbTransportPriority`]:
/// - [`UsbTransportPriority::PreferUsb`]: dial USB ADB at `t = 0ms`; `<1ms` `ECONNREFUSED` wakes
///   LAN (`+60ms` cap), Tailscale (`+80ms`, waking early if LAN fails), Global IPv6/WAN
///   (`+120ms` when Tailscale is also present, `+80ms` otherwise), and P2P (`+350ms`, waking
///   early once both USB and all direct candidates fail).
/// - [`UsbTransportPriority::UsbOnly`]: strictly dial ONLY the USB ADB bridge (`usb_bridge_port`);
///   never spawn LAN, Tailscale, or P2P tasks.
/// - [`UsbTransportPriority::PreferLan`]: dial native UDP LAN at `t = 0ms`, starting USB ADB at
///   `+100ms` (or immediately on LAN fail) and P2P at `+350ms`.
#[allow(clippy::too_many_arguments)]
pub async fn connect_race_with_options(
    candidates: &[SocketAddr],
    pinned_fp: Option<&str>,
    p2p_endpoint_id: Option<&str>,
    p2p_enabled: bool,
    custom_relay_url: Option<&str>,
    usb_bridge_port: Option<u16>,
    usb_priority: UsbTransportPriority,
    connect_timeout: Duration,
) -> Result<(VelaSession, String, String), TransportError> {
    connect_race_with_handoff(
        candidates,
        pinned_fp,
        p2p_endpoint_id,
        p2p_enabled,
        custom_relay_url,
        usb_bridge_port,
        usb_priority,
        connect_timeout,
        None,
    )
    .await
}

/// As [`connect_race_with_options`], with the previous authenticated direct address
/// for the first reconnect after a Windows session handoff. Never adds a candidate.
#[allow(clippy::too_many_arguments)]
pub async fn connect_race_with_handoff(
    candidates: &[SocketAddr],
    pinned_fp: Option<&str>,
    p2p_endpoint_id: Option<&str>,
    p2p_enabled: bool,
    custom_relay_url: Option<&str>,
    usb_bridge_port: Option<u16>,
    usb_priority: UsbTransportPriority,
    connect_timeout: Duration,
    handoff_addr: Option<SocketAddr>,
) -> Result<(VelaSession, String, String), TransportError> {
    tls::install_crypto_provider();
    let (pinned, recovered_p2p_id) = parse_pinned_tls_or_legacy_p2p(pinned_fp)?;

    if usb_priority == UsbTransportPriority::UsbOnly {
        let Some(port) = usb_bridge_port else {
            return Err(TransportError::AllEndpointsFailed(
                "usb-only: USB bridge port not configured".into(),
            ));
        };
        return connect_single_usb(port, pinned, connect_timeout)
            .await
            .map_err(|e| TransportError::AllEndpointsFailed(format!("usb-only: usb:{port}: {e}")));
    }

    let p2p_id_owned = p2p_endpoint_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(recovered_p2p_id);
    let use_p2p = p2p_enabled && p2p_id_owned.is_some();
    let use_usb = usb_bridge_port.is_some();

    if candidates.is_empty() && !use_p2p && !use_usb {
        return Err(TransportError::AllEndpointsFailed(
            "no candidate addresses or P2P endpoint ID".into(),
        ));
    }

    let relay_owned = custom_relay_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if use_p2p {
        // Validate relay URL upfront so malformed URLs fail cleanly.
        let _ = p2p::parse_custom_relay_url(relay_owned.as_deref())?;
    }

    let total_attempts = usize::from(use_usb) + candidates.len() + usize::from(use_p2p);
    // Dropping the race (including caller cancellation) cancels every pending dial and backoff.
    let mut attempts = tokio::task::JoinSet::new();
    let (tx, mut rx) =
        tokio::sync::mpsc::channel::<Result<(VelaSession, String, String), String>>(total_attempts);

    let (usb_failed_tx, usb_failed_rx) = watch::channel(!use_usb);
    let remaining_direct = Arc::new(AtomicUsize::new(candidates.len()));
    let (direct_failed_tx, direct_failed_rx) = watch::channel(candidates.is_empty());

    if let Some(port) = usb_bridge_port {
        let tx = tx.clone();
        let has_direct = !candidates.is_empty();
        let mut direct_failed_rx = direct_failed_rx.clone();
        let usb_failed_tx = usb_failed_tx.clone();
        attempts.spawn(async move {
            if usb_priority == UsbTransportPriority::PreferLan && has_direct {
                // Prefer native UDP LAN at t=0ms; start USB ADB bridge at +100ms
                // (or immediately once all direct candidates fail).
                tokio::select! {
                    biased;
                    _ = direct_failed_rx.wait_for(|&done| done) => {}
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
            let res = connect_single_usb(port, pinned, connect_timeout).await;
            match res {
                Ok(winner) => {
                    let _ = tx.send(Ok(winner)).await;
                }
                Err(e) => {
                    let _ = usb_failed_tx.send(true);
                    let _ = tx.send(Err(format!("usb:{port}: {e}"))).await;
                }
            }
        });
    }

    let lan_count = candidates
        .iter()
        .filter(|&&a| classify_direct_candidate_tier(a) == DirectCandidateTier::Lan)
        .count();
    let has_lan = lan_count > 0;
    let has_tailscale = candidates
        .iter()
        .any(|&a| classify_direct_candidate_tier(a) == DirectCandidateTier::Tailscale);
    let remaining_lan = Arc::new(AtomicUsize::new(lan_count));
    let (lan_failed_tx, lan_failed_rx) = watch::channel(lan_count == 0);

    let mut lan_idx = 0usize;
    let mut ts_idx = 0usize;
    let mut wan_idx = 0usize;

    for &addr in candidates {
        let tier = classify_direct_candidate_tier(addr);
        let tier_index = match tier {
            DirectCandidateTier::Lan => {
                let i = lan_idx;
                lan_idx += 1;
                i
            }
            DirectCandidateTier::Tailscale => {
                let i = ts_idx;
                ts_idx += 1;
                i
            }
            DirectCandidateTier::GlobalWan => {
                let i = wan_idx;
                wan_idx += 1;
                i
            }
        };
        let tx = tx.clone();
        let remaining_direct = remaining_direct.clone();
        let direct_failed_tx = direct_failed_tx.clone();
        let remaining_lan = remaining_lan.clone();
        let lan_failed_tx = lan_failed_tx.clone();
        let mut usb_failed_rx = usb_failed_rx.clone();
        let mut lan_failed_rx = lan_failed_rx.clone();
        attempts.spawn(async move {
            if tier == DirectCandidateTier::Lan {
                if tier_index == 0 && usb_priority == UsbTransportPriority::PreferUsb && use_usb {
                    // Give USB ADB a 60ms head start; unplugged <1ms ECONNREFUSED wakes LAN immediately.
                    tokio::select! {
                        biased;
                        _ = usb_failed_rx.wait_for(|&done| done) => {}
                        _ = tokio::time::sleep(Duration::from_millis(60)) => {}
                    }
                } else {
                    let delay =
                        direct_candidate_launch_delay(tier, has_lan, has_tailscale, tier_index);
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                }
            } else {
                let delay = direct_candidate_launch_delay(tier, has_lan, has_tailscale, tier_index);
                if !delay.is_zero() {
                    if has_lan && tier == DirectCandidateTier::Tailscale && tier_index == 0 {
                        // Wake primary Tailscale immediately if all LAN candidates fail fast on 5G.
                        tokio::select! {
                            biased;
                            _ = lan_failed_rx.wait_for(|&done| done) => {}
                            _ = tokio::time::sleep(delay) => {}
                        }
                    } else {
                        tokio::time::sleep(delay).await;
                    }
                }
            }
            let started = Instant::now();
            let mut res = connect_single(addr, pinned, connect_timeout).await;
            if res.is_err() {
                // Wake lower tiers on the initial failure even when the old Windows listener
                // is still refusing connections. They can win at any point during handoff.
                if tier == DirectCandidateTier::Lan
                    && remaining_lan.fetch_sub(1, Ordering::AcqRel) == 1
                {
                    let _ = lan_failed_tx.send(true);
                }
                if remaining_direct.fetch_sub(1, Ordering::AcqRel) == 1 {
                    let _ = direct_failed_tx.send(true);
                }
                if handoff_addr == Some(addr) && pinned.is_some() {
                    // The replacement listener typically takes ~1s to start. Retry only an
                    // explicit QUIC refusal, never TLS, application close or a silent path.
                    for delay_ms in [125, 250, 400, 600] {
                        if !matches!(&res, Err(TransportError::Connection(
                            quinn::ConnectionError::ConnectionClosed(close)
                        )) if close.error_code == quinn::TransportErrorCode::CONNECTION_REFUSED)
                        {
                            break;
                        }
                        let delay = Duration::from_millis(delay_ms);
                        if connect_timeout.saturating_sub(started.elapsed()) <= delay {
                            break;
                        }
                        tokio::time::sleep(delay).await;
                        let remaining = connect_timeout.saturating_sub(started.elapsed());
                        if remaining.is_zero() {
                            break;
                        }
                        tracing::debug!(delay_ms, "redialing refused Windows handoff path");
                        res = connect_single(addr, pinned, remaining).await;
                    }
                }
            }
            let _ = tx
                .send(
                    res.map(|(sess, a, fp)| (sess, a.to_string(), fp))
                        .map_err(|e| format!("{addr}: {e}")),
                )
                .await;
        });
    }

    if let Some(p2p_id) = p2p_id_owned
        && use_p2p
    {
        let tx = tx.clone();
        let has_direct = !candidates.is_empty();
        let mut usb_failed_rx = usb_failed_rx.clone();
        let mut direct_failed_rx = direct_failed_rx.clone();
        attempts.spawn(async move {
            if let Some(delay) = p2p_launch_delay(has_direct, has_tailscale, use_usb) {
                if has_direct {
                    // Tier 3: P2P starts after `delay` (+1,200ms with Tailscale, +350ms otherwise),
                    // waking immediately (<1ms) once BOTH USB and all direct candidates fail.
                    let all_higher_failed = async {
                        let _ = usb_failed_rx.wait_for(|&done| done).await;
                        let _ = direct_failed_rx.wait_for(|&done| done).await;
                    };
                    tokio::select! {
                        biased;
                        _ = all_higher_failed => {}
                        _ = tokio::time::sleep(delay) => {}
                    }
                } else {
                    // Empty direct candidates: give USB-C wired bridge at most 60ms (wakes <1ms on ECONNREFUSED).
                    tokio::select! {
                        biased;
                        _ = usb_failed_rx.wait_for(|&done| done) => {}
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
            }
            let res = connect_single_p2p(&p2p_id, relay_owned.as_deref(), connect_timeout).await;
            let _ = tx
                .send(res.map_err(|e| format!("p2p({p2p_id}): {e}")))
                .await;
        });
    }
    drop(tx);

    let outcome = collect_happy_eyeballs_winner(
        &mut rx,
        &usb_failed_rx,
        &direct_failed_rx,
        &lan_failed_rx,
        RELAY_WINNER_DIRECT_GRACE,
        LAN_WINNER_GRACE,
        |superseded: VelaSession| superseded.close(),
    )
    .await;
    drop(attempts);
    // Keep watch senders alive until the race completes so receivers only wake on explicit `true`.
    drop((usb_failed_tx, direct_failed_tx, lan_failed_tx));
    match outcome {
        Ok(winner) => Ok(winner),
        Err(errors) => Err(TransportError::AllEndpointsFailed(errors.join("; "))),
    }
}

fn usb_bridge_eof_error() -> TransportError {
    TransportError::Io(std::io::Error::new(
        std::io::ErrorKind::UnexpectedEof,
        "USB ADB bridge closed by peer (EOF)",
    ))
}

async fn connect_single_usb(
    bridge_port: u16,
    pinned: Option<[u8; 32]>,
    timeout: Duration,
) -> Result<(VelaSession, String, String), TransportError> {
    let (local_udp_addr, guard) = UsbBridgeClient::connect(bridge_port).await?;
    let eof_notify = guard.eof_notify();
    let eof_fut = eof_notify.notified();
    tokio::pin!(eof_fut);
    eof_fut.as_mut().enable();
    if guard.is_eof() {
        return Err(usb_bridge_eof_error());
    }
    let (mut session, _addr, fp_hex) = tokio::select! {
        biased;
        _ = &mut eof_fut => return Err(usb_bridge_eof_error()),
        res = connect_single(local_udp_addr, pinned, timeout) => res?,
    };
    if guard.is_eof() {
        session.close();
        return Err(usb_bridge_eof_error());
    }
    session.attach_usb_bridge(guard);
    Ok((session, "usb:wired".to_string(), fp_hex))
}

/// Connects directly to `addr` presenting an explicit Ed25519 `ClientIdentity` (useful for
/// multi-client auth tests and callers managing per-profile client identities).
pub async fn connect_direct_with_identity(
    addr: SocketAddr,
    pinned_fp_hex: Option<&str>,
    client_identity: &ClientIdentity,
    timeout: Duration,
) -> Result<(VelaSession, SocketAddr, String), TransportError> {
    tls::install_crypto_provider();
    let pinned = match pinned_fp_hex {
        Some(hex) if !hex.trim().is_empty() => Some(
            parse_fingerprint_hex(hex)
                .map_err(|e| TransportError::Tls(format!("invalid pinned fingerprint: {e}")))?,
        ),
        _ => None,
    };
    connect_single_with_identity(addr, pinned, Some(client_identity), timeout).await
}

async fn connect_single(
    addr: SocketAddr,
    pinned: Option<[u8; 32]>,
    timeout: Duration,
) -> Result<(VelaSession, SocketAddr, String), TransportError> {
    connect_single_with_identity(addr, pinned, None, timeout).await
}

async fn connect_single_with_identity(
    addr: SocketAddr,
    pinned: Option<[u8; 32]>,
    explicit_identity: Option<&ClientIdentity>,
    timeout: Duration,
) -> Result<(VelaSession, SocketAddr, String), TransportError> {
    let (udp_sock, dial_addr) = create_client_udp_socket_for_target(addr)?;
    let mut endpoint = Endpoint::new(
        EndpointConfig::default(),
        None,
        udp_sock,
        Arc::new(quinn::TokioRuntime),
    )?;
    let (mut client_config, observed_fp) = match explicit_identity {
        Some(id) => tls::build_client_config_with_identity(pinned, id)?,
        None => tls::build_client_config(pinned)?,
    };
    let rtc_cwnd_floor = Arc::new(AtomicU64::new(0));
    client_config.transport_config(build_transport_config_with_rtc_floor(
        rtc_cwnd_floor.clone(),
    ));
    endpoint.set_default_client_config(client_config);

    let connecting = endpoint.connect(dial_addr, "vela.local")?;
    let conn = tokio::time::timeout(timeout, connecting)
        .await
        .map_err(|_| TransportError::Tls("QUIC handshake timed out".into()))??;

    let qconn = QuicConn::Direct {
        conn,
        client_endpoint: Some(endpoint),
    };
    let (ctrl_send, ctrl_recv) = qconn.open_bi().await?;
    let fp_hex = observed_fp
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map(|b| format_fingerprint_hex(&b))
        .unwrap_or_default();

    let peer_auth_id = qconn.peer_auth_id();
    Ok((
        VelaSession::new(
            qconn,
            ctrl_send,
            ctrl_recv,
            None,
            peer_auth_id,
            rtc_cwnd_floor,
        ),
        addr,
        fp_hex,
    ))
}

async fn connect_single_p2p(
    endpoint_id_str: &str,
    custom_relay_url: Option<&str>,
    timeout: Duration,
) -> Result<(VelaSession, String, String), TransportError> {
    let (ep, conn, path_label) = p2p::dial_p2p(endpoint_id_str, custom_relay_url, timeout).await?;
    let verified_peer_id = format!("p2p:{}", conn.remote_id());
    let qconn = QuicConn::P2p {
        conn,
        owned_endpoint: Some(Arc::new(OwnedP2pEndpoint::new(ep))),
    };
    let (ctrl_send, ctrl_recv) = qconn.open_bi().await?;
    Ok((
        VelaSession::new(
            qconn,
            ctrl_send,
            ctrl_recv,
            None,
            Some(verified_peer_id.clone()),
            Arc::new(AtomicU64::new(0)),
        ),
        path_label,
        verified_peer_id,
    ))
}

#[derive(Debug)]
pub enum ReceivedMedia {
    Video {
        header: VideoFrameHeader,
        payload: Bytes,
    },
    Still {
        header: StillFrameHeader,
        payload: Bytes,
    },
    Audio {
        header: AudioFrameHeader,
        payload: Bytes,
    },
}

struct InFlightStream {
    gop_id: u32,
    is_keyframe: bool,
    is_disposable: bool,
    payload_bytes: usize,
    started_at: Instant,
    abort_handle: tokio::task::AbortHandle,
}

#[derive(Default)]
struct SendVideoState {
    active_gop: Option<u32>,
    stall_notified_gop: Option<u32>,
    gop_epoch: u64,
    in_flight: Vec<InFlightStream>,
    /// Prior-GOP IDRs that were still draining within their IDR transmission budget when a newer
    /// GOP IDR arrived; allowed to finish cleanly (or aborted once their IDR budget expires)
    /// without polluting `in_flight` or triggering false stalls on the new GOP.
    draining_prior_idrs: Vec<InFlightStream>,
    /// Timestamp when the current `active_gop`'s in-flight IDR was observed finished, so same-GOP
    /// P-frames queued behind a legitimately draining IDR aren't falsely flagged stalled at 200ms.
    active_gop_idr_finished_at: Option<(u32, Instant)>,
}

impl SendVideoState {
    fn abort_all_for_rtc_handoff(&mut self) {
        self.gop_epoch = self.gop_epoch.wrapping_add(1);
        self.active_gop_idr_finished_at = None;
        for item in self.in_flight.drain(..) {
            if !item.abort_handle.is_finished() {
                item.abort_handle.abort();
            }
        }
        for item in self.draining_prior_idrs.drain(..) {
            if !item.abort_handle.is_finished() {
                item.abort_handle.abort();
            }
        }
    }

    fn prune_draining_prior_idrs(&mut self, now: Instant, rtt: Duration) {
        self.draining_prior_idrs.retain(|item| {
            if item.abort_handle.is_finished() {
                return false;
            }
            let age_ms = now.duration_since(item.started_at).as_millis() as u64;
            let budget_ms = compute_idr_stall_budget_ms(rtt, item.payload_bytes);
            if age_ms > budget_ms {
                item.abort_handle.abort();
                return false;
            }
            true
        });
    }

    /// Updates GOP epoch and stall state before opening a uni-stream.
    /// Returns `None` if `header` already belongs to an obsolete older GOP; otherwise returns
    /// `Some((captured_epoch, needs_idr))`.
    fn prepare_frame(
        &mut self,
        header: &VideoFrameHeader,
        now: Instant,
        rtt: Duration,
    ) -> Option<(u64, bool)> {
        if self.active_gop.is_some_and(|active| header.gop_id < active) {
            return None;
        }

        self.prune_draining_prior_idrs(now, rtt);

        if header.is_keyframe() && self.active_gop.is_none_or(|active| header.gop_id > active) {
            self.active_gop = Some(header.gop_id);
            self.gop_epoch = self.gop_epoch.wrapping_add(1);
            self.active_gop_idr_finished_at = None;
            // Abort obsolete P-frames and expired prior IDRs from older GOPs so they never block
            // bandwidth, while letting any actively draining prior IDR still within its size/RTT
            // budget finish cleanly instead of triggering a RESET_STREAM(1) abort spiral.
            let old_in_flight = std::mem::take(&mut self.in_flight);
            for item in old_in_flight {
                if item.abort_handle.is_finished() {
                    continue;
                }
                if item.gop_id < header.gop_id {
                    if item.is_keyframe {
                        let age_ms = now.duration_since(item.started_at).as_millis() as u64;
                        let budget_ms = compute_idr_stall_budget_ms(rtt, item.payload_bytes);
                        if age_ms <= budget_ms {
                            self.draining_prior_idrs.push(item);
                            continue;
                        }
                    }
                    item.abort_handle.abort();
                } else {
                    self.in_flight.push(item);
                }
            }
            return Some((self.gop_epoch, false));
        }

        if self.active_gop.is_none() {
            self.active_gop = Some(header.gop_id);
        }

        // Pass 1: prune completed tasks and detect whether the current GOP's IDR is actively
        // draining within its size/RTT-aware transmission budget.
        let active_gop = self.active_gop;
        let mut active_idr_draining = false;
        let mut idr_just_finished_at = None;
        self.in_flight.retain(|item| {
            if item.abort_handle.is_finished() {
                if item.is_keyframe && Some(item.gop_id) == active_gop {
                    idr_just_finished_at = Some((item.gop_id, now));
                }
                return false;
            }
            if item.is_keyframe && Some(item.gop_id) == active_gop {
                let age_ms = now.duration_since(item.started_at).as_millis() as u64;
                let budget_ms = compute_idr_stall_budget_ms(rtt, item.payload_bytes);
                if age_ms <= budget_ms {
                    active_idr_draining = true;
                }
            }
            true
        });
        if let Some(finished) = idr_just_finished_at {
            self.active_gop_idr_finished_at = Some(finished);
        }

        // Pass 2: prune stalled disposable frames (RTT-adaptive `[80ms, 280ms]`) and detect stalls:
        // - In-flight IDRs use `compute_idr_stall_budget_ms(rtt, payload_bytes)` ([600ms, 1800ms]).
        // - Reference P-frames use `compute_ref_frame_stall_budget_ms(rtt)` ([200ms, 900ms]),
        //   excluding wait time spent queued behind their own GOP's actively draining IDR.
        // Requests at most ONE new IDR per GOP (including GOP 0) instead of cascading drops.
        let mut saw_ref_stall = false;
        let idr_finished_at = self.active_gop_idr_finished_at;
        let disposable_budget_ms = compute_disposable_frame_stall_budget_ms(rtt);
        let ref_budget_ms = compute_ref_frame_stall_budget_ms(rtt);
        self.in_flight.retain(|item| {
            let age_ms = now.duration_since(item.started_at).as_millis() as u64;
            if item.is_disposable && age_ms > disposable_budget_ms {
                item.abort_handle.abort();
                return false;
            }
            if item.is_keyframe {
                let budget_ms = compute_idr_stall_budget_ms(rtt, item.payload_bytes);
                if age_ms > budget_ms {
                    saw_ref_stall = true;
                }
            } else if !item.is_disposable && !active_idr_draining {
                let effective_start = match idr_finished_at {
                    Some((gop, done_at)) if gop == item.gop_id && item.started_at < done_at => {
                        done_at
                    }
                    _ => item.started_at,
                };
                let ref_age_ms = now.duration_since(effective_start).as_millis() as u64;
                if ref_age_ms > ref_budget_ms {
                    saw_ref_stall = true;
                }
            }
            true
        });
        let mut needs_idr = false;
        if saw_ref_stall
            && let Some(active) = self.active_gop
            && self
                .stall_notified_gop
                .is_none_or(|notified| notified < active)
        {
            self.stall_notified_gop = Some(active);
            needs_idr = true;
        }
        Some((self.gop_epoch, needs_idr))
    }

    fn note_open_uni_timeout(&mut self) -> bool {
        if let Some(active) = self.active_gop
            && self
                .stall_notified_gop
                .is_none_or(|notified| notified < active)
        {
            self.stall_notified_gop = Some(active);
            return true;
        }
        false
    }

    fn is_epoch_current(&self, gop_id: u32, captured_epoch: u64) -> bool {
        self.gop_epoch == captured_epoch && self.active_gop.is_none_or(|active| gop_id >= active)
    }
}

/// RAII guard guaranteeing that any aborted/cancelled video `QuicSendStream` explicitly emits
/// QUIC `RESET_STREAM(1)` instead of implicitly finishing a truncated stream on `Drop`.
struct ResetOnDropStream(Option<QuicSendStream>);

impl ResetOnDropStream {
    fn new(stream: QuicSendStream) -> Self {
        Self(Some(stream))
    }

    async fn write_all(&mut self, buf: &[u8]) -> Result<(), TransportError> {
        if let Some(s) = self.0.as_mut() {
            s.write_all(buf).await
        } else {
            Err(TransportError::Closed)
        }
    }

    /// Marks the stream finished (FIN queued) and awaits peer acknowledgment of all buffered data
    /// (`stopped().await`). While bytes remain buffered or in flight, aborting the enclosing task
    /// (obsolete GOP or expired disposable frame) triggers `Drop` -> `RESET_STREAM(1)`, immediately
    /// freeing QUIC send-buffer bytes and peer uni-stream concurrency slots.
    async fn finish_and_await_delivery(&mut self) {
        if let Some(s) = self.0.as_mut() {
            s.finish();
            s.stopped().await;
            self.0 = None;
        }
    }

    fn reset(&mut self, code: u32) {
        if let Some(mut s) = self.0.take() {
            s.reset(code);
        }
    }
}

impl Drop for ResetOnDropStream {
    fn drop(&mut self) {
        if let Some(mut s) = self.0.take() {
            s.reset(1);
        }
    }
}

/// Small bounded GOP-aware reorder buffer that heals minor Wi-Fi/QUIC uni-stream reordering
/// (e.g. a small P-frame arriving 0.5ms ahead of a larger preceding frame) while ensuring:
/// - Dropped disposable frames skip with **0ms stall** when stream reset is observed.
/// - Any other missing frame within `self.latest_gop` times out after
///   `compute_video_reorder_timeout(rtt)` (`3 * RTT`, clamped to `[80ms, 200ms]`, default
///   `VIDEO_REORDER_TIMEOUT = 80ms`) instead of stalling for 16 frames.
/// - Gap timeouts and overflow drains operate strictly within `self.latest_gop` and NEVER promote
///   `latest_gop` on a non-IDR frame; future-GOP deltas wait in a bounded side map until their
///   matching IDR arrives (or are discarded if superseded / cap exceeded without an IDR).
#[derive(Default)]
struct VideoReorderBuffer {
    latest_gop: u32,
    next_expected_frame: Option<u32>,
    /// Out-of-order frames belonging strictly to `self.latest_gop`, tagged with arrival time
    /// so healing an older gap automatically re-anchors `gap_started_at` to the next gap's
    /// true start time instead of prematurely expiring newly buffered frames.
    buffered: BTreeMap<u32, (Instant, VideoFrameHeader, Bytes)>,
    /// Early non-keyframe deltas from future GOPs (`gop_id > self.latest_gop`).
    future_gop_buffered: BTreeMap<(u32, u32), (Instant, VideoFrameHeader, Bytes)>,
    dropped_disposable: BTreeSet<(u32, u32)>,
    gap_started_at: Option<Instant>,
}

impl VideoReorderBuffer {
    fn advance_over_dropped_disposable(&mut self) {
        while let Some(expected) = self.next_expected_frame {
            if self.dropped_disposable.remove(&(self.latest_gop, expected)) {
                self.next_expected_frame = Some(expected.wrapping_add(1));
            } else {
                break;
            }
        }
    }

    fn sync_gap_timer_from_oldest(&mut self) {
        self.gap_started_at = self
            .buffered
            .first_key_value()
            .map(|(_, (arrived_at, _, _))| *arrived_at);
    }

    fn mark_disposable_dropped(&mut self, gop_id: u32, frame_id: u32) -> bool {
        if gop_id < self.latest_gop {
            return false;
        }
        if self.dropped_disposable.len() >= 256 {
            self.dropped_disposable.pop_first();
        }
        self.dropped_disposable.insert((gop_id, frame_id));
        if gop_id == self.latest_gop {
            self.advance_over_dropped_disposable();
        }
        true
    }

    fn pop_ready(&mut self) -> Option<(VideoFrameHeader, Bytes)> {
        self.advance_over_dropped_disposable();
        let expected = self.next_expected_frame?;
        let (_, header, payload) = self.buffered.remove(&expected)?;
        self.next_expected_frame = Some(expected.wrapping_add(1));
        self.advance_over_dropped_disposable();
        self.sync_gap_timer_from_oldest();
        Some((header, payload))
    }

    #[cfg(test)]
    fn next_gap_deadline(&self) -> Option<Instant> {
        self.next_gap_deadline_with(VIDEO_REORDER_TIMEOUT)
    }

    fn next_gap_deadline_with(&self, timeout: Duration) -> Option<Instant> {
        if self.buffered.is_empty() {
            return None;
        }
        self.gap_started_at.map(|t| t + timeout)
    }

    #[cfg(test)]
    fn pop_timed_out(&mut self, now: Instant) -> Option<(VideoFrameHeader, Bytes)> {
        self.pop_timed_out_with(now, VIDEO_REORDER_TIMEOUT)
    }

    fn pop_timed_out_with(
        &mut self,
        now: Instant,
        timeout: Duration,
    ) -> Option<(VideoFrameHeader, Bytes)> {
        if let Some(ready) = self.pop_ready() {
            return Some(ready);
        }
        let started = self.gap_started_at?;
        if now.saturating_duration_since(started) < timeout {
            return None;
        }
        // Strictly drain within `self.latest_gop`; NEVER promote `latest_gop` on non-IDR frames.
        let (fid, (_, header, payload)) = self.buffered.pop_first()?;
        self.next_expected_frame = Some(fid.wrapping_add(1));
        self.advance_over_dropped_disposable();
        self.gap_started_at = self
            .buffered
            .first_key_value()
            .map(|(_, (ts, _, _))| (*ts).max(now));
        Some((header, payload))
    }

    fn should_accept_header(&self, header: &VideoFrameHeader) -> bool {
        if header.is_keyframe() && header.gop_id >= self.latest_gop {
            return true;
        }
        if header.gop_id < self.latest_gop {
            return false;
        }
        if header.gop_id == self.latest_gop
            && let Some(expected) = self.next_expected_frame
            && header.frame_id < expected
        {
            return false;
        }
        true
    }

    #[cfg(test)]
    fn push(
        &mut self,
        header: VideoFrameHeader,
        payload: Bytes,
    ) -> Option<(VideoFrameHeader, Bytes)> {
        self.push_at(Instant::now(), header, payload)
    }

    fn push_at(
        &mut self,
        now: Instant,
        header: VideoFrameHeader,
        payload: Bytes,
    ) -> Option<(VideoFrameHeader, Bytes)> {
        if header.is_keyframe() && header.gop_id >= self.latest_gop {
            // Keep any delta frames from this exact new GOP that arrived slightly ahead of the IDR,
            // and drop everything from obsolete older GOPs.
            let new_gop = header.gop_id;
            let key_fid = header.frame_id;
            if new_gop == self.latest_gop {
                self.buffered.retain(|&f, _| f > key_fid);
            } else {
                self.buffered.clear();
            }
            let old_future = std::mem::take(&mut self.future_gop_buffered);
            for ((g, f), item) in old_future {
                if g == new_gop && f > key_fid {
                    self.buffered.insert(f, item);
                } else if g > new_gop {
                    self.future_gop_buffered.insert((g, f), item);
                }
            }
            self.dropped_disposable
                .retain(|&(g, f)| (g == new_gop && f > key_fid) || g > new_gop);
            self.latest_gop = new_gop;
            self.next_expected_frame = Some(key_fid.wrapping_add(1));
            self.advance_over_dropped_disposable();
            self.gap_started_at = if self.buffered.is_empty() {
                None
            } else {
                Some(now)
            };
            return Some((header, payload));
        }

        if header.gop_id < self.latest_gop {
            return None;
        }

        if header.gop_id == self.latest_gop {
            self.advance_over_dropped_disposable();
            match self.next_expected_frame {
                None => {
                    self.next_expected_frame = Some(header.frame_id.wrapping_add(1));
                    self.advance_over_dropped_disposable();
                    return Some((header, payload));
                }
                Some(expected) if header.frame_id == expected => {
                    self.next_expected_frame = Some(expected.wrapping_add(1));
                    self.advance_over_dropped_disposable();
                    self.sync_gap_timer_from_oldest();
                    return Some((header, payload));
                }
                Some(expected) if header.frame_id < expected => {
                    return None;
                }
                Some(_) => {}
            }

            // Out-of-order P-frame within the current GOP (`self.latest_gop`).
            self.buffered
                .insert(header.frame_id, (now, header, payload));
            self.sync_gap_timer_from_oldest();
            if self.buffered.len() > MAX_VIDEO_REORDER_FRAMES
                && let Some((fid, (_, hdr, pay))) = self.buffered.pop_first()
            {
                self.next_expected_frame = Some(fid.wrapping_add(1));
                self.advance_over_dropped_disposable();
                self.gap_started_at = self
                    .buffered
                    .first_key_value()
                    .map(|(_, (ts, _, _))| (*ts).max(now));
                return Some((hdr, pay));
            }
            return None;
        }

        // Non-keyframe delta from a future GOP (`header.gop_id > self.latest_gop`) that beat its
        // IDR. Hold in bounded `future_gop_buffered` without arming `gap_started_at` and NEVER
        // promote `latest_gop` or emit ahead of the matching IDR.
        let key = (header.gop_id, header.frame_id);
        if let std::collections::btree_map::Entry::Occupied(mut e) =
            self.future_gop_buffered.entry(key)
        {
            e.insert((now, header, payload));
            return None;
        }
        if self.future_gop_buffered.len() >= MAX_VIDEO_REORDER_FRAMES {
            if let Some(&(min_gop, _)) = self.future_gop_buffered.keys().next() {
                if min_gop < header.gop_id {
                    self.future_gop_buffered.pop_first();
                    self.future_gop_buffered.insert(key, (now, header, payload));
                } else if let Some(&max_key) = self.future_gop_buffered.keys().next_back()
                    && key < max_key
                {
                    self.future_gop_buffered.pop_last();
                    self.future_gop_buffered.insert(key, (now, header, payload));
                }
            }
            return None;
        }
        self.future_gop_buffered.insert(key, (now, header, payload));
        None
    }
}

fn is_newer_dgram_seq(seq: u32, last: Option<u32>) -> bool {
    match last {
        None => true,
        Some(prev) => {
            let diff = seq.wrapping_sub(prev);
            diff != 0 && diff < (u32::MAX / 2)
        }
    }
}

fn is_newer_u16_seq(candidate: u16, current: u16) -> bool {
    if candidate == 0 {
        return false;
    }
    if current == 0 {
        return true;
    }
    let diff = candidate.wrapping_sub(current);
    diff != 0 && diff < 32_768
}

/// Reconciles a reliable `0x06` `CursorUpdate` header against the freshest received `0x16`
/// `CursorPosition` datagram `(ts, dx, dy, decho)` so neither a retransmitted PNG sprite packet
/// nor a delayed `0x06` settle anchor can pull the cursor backward over a fresher `0x16` update.
fn reconcile_reliable_cursor_with_datagram(
    hdr: &mut CursorUpdateHeader,
    has_png: bool,
    pos_guard: &mut Option<(Instant, f32, f32, u16)>,
    now: Instant,
) {
    if !hdr.visible {
        *pos_guard = None;
        return;
    }
    let Some((ts, dx, dy, decho)) = *pos_guard else {
        return;
    };
    let elapsed = now.saturating_duration_since(ts);
    if elapsed > Duration::from_millis(1_500) {
        *pos_guard = None;
        return;
    }
    if has_png || is_newer_u16_seq(decho, hdr.input_echo_seq) || elapsed < Duration::from_millis(45)
    {
        hdr.x_norm = dx;
        hdr.y_norm = dy;
        if is_newer_u16_seq(decho, hdr.input_echo_seq) {
            hdr.input_echo_seq = decho;
        }
    } else {
        *pos_guard = None;
    }
}

/// Steady-state bounded Host -> Client audio queue depth (`8 * 20ms = 160ms`).
/// Whenever a stalled consumer lets queued packets age past `AUDIO_RX_STALE_DROP_AGE`, oldest
/// stale packets are evicted so playback never accumulates >160ms of transport backlog.
const MAX_AUDIO_RX_QUEUE_PACKETS: usize = 8;
/// Short-burst headroom (`12` packets) for instantaneous loopback/QUIC bursts (`< 40ms` old)
/// before hard-capping by dropping oldest packets (replacing the old 64-packet / 1.28s channel).
const MAX_AUDIO_RX_BURST_PACKETS: usize = 12;
const AUDIO_RX_STALE_DROP_AGE: Duration = Duration::from_millis(40);

struct BoundedAudioRxInner {
    queue: VecDeque<(Instant, AudioFrameHeader, Bytes)>,
    closed: bool,
    dropped_stale: u64,
}

struct BoundedAudioRxState {
    inner: std::sync::Mutex<BoundedAudioRxInner>,
    notify: Notify,
    sender_count: AtomicUsize,
    steady_capacity: usize,
    burst_capacity: usize,
}

struct BoundedAudioRxSender {
    state: Arc<BoundedAudioRxState>,
}

impl Clone for BoundedAudioRxSender {
    fn clone(&self) -> Self {
        self.state.sender_count.fetch_add(1, Ordering::Relaxed);
        Self {
            state: self.state.clone(),
        }
    }
}

impl Drop for BoundedAudioRxSender {
    fn drop(&mut self) {
        if self.state.sender_count.fetch_sub(1, Ordering::AcqRel) == 1 {
            {
                let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.closed = true;
            }
            self.state.notify.notify_waiters();
        }
    }
}

impl BoundedAudioRxSender {
    /// Non-blocking freshness-preserving enqueue: evicts the oldest stale packet(s) whenever a
    /// stalled consumer lets the queue reach `steady_capacity` (8 packets / 160ms) with aged
    /// entries, and hard-caps even 0ms bursts at `burst_capacity` (12 packets).
    fn push_fresh(&self, item: (AudioFrameHeader, Bytes)) {
        self.push_fresh_at(item, Instant::now());
    }

    fn push_fresh_at(&self, item: (AudioFrameHeader, Bytes), now: Instant) {
        let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return;
        }
        while guard.queue.len() >= self.state.burst_capacity {
            guard.queue.pop_front();
            guard.dropped_stale = guard.dropped_stale.saturating_add(1);
        }
        while guard.queue.len() >= self.state.steady_capacity {
            let oldest_stale = guard.queue.front().is_some_and(|(enqueued_at, _, _)| {
                now.saturating_duration_since(*enqueued_at) >= AUDIO_RX_STALE_DROP_AGE
            });
            if !oldest_stale {
                break;
            }
            guard.queue.pop_front();
            guard.dropped_stale = guard.dropped_stale.saturating_add(1);
        }
        guard.queue.push_back((now, item.0, item.1));
        drop(guard);
        self.state.notify.notify_one();
    }
}

struct BoundedAudioRxReceiver {
    state: Arc<BoundedAudioRxState>,
}

impl BoundedAudioRxReceiver {
    fn try_recv(
        &self,
    ) -> Result<(AudioFrameHeader, Bytes), tokio::sync::mpsc::error::TryRecvError> {
        let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, header, payload)) = guard.queue.pop_front() {
            Ok((header, payload))
        } else if guard.closed {
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        } else {
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        }
    }

    /// Cancel-safe async receive for `tokio::select!`.
    async fn recv(&self) -> Option<(AudioFrameHeader, Bytes)> {
        loop {
            let notified = self.state.notify.notified();
            tokio::pin!(notified);
            // Register waiter before inspecting the queue so a concurrent push cannot be missed.
            notified.as_mut().enable();
            {
                let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((_, header, payload)) = guard.queue.pop_front() {
                    return Some((header, payload));
                }
                if guard.closed {
                    return None;
                }
            }
            notified.await;
        }
    }

    #[cfg(test)]
    fn dropped_stale(&self) -> u64 {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dropped_stale
    }
}

fn bounded_audio_rx_channel(
    steady_capacity: usize,
    burst_capacity: usize,
) -> (BoundedAudioRxSender, BoundedAudioRxReceiver) {
    let steady = steady_capacity.max(1);
    let burst = burst_capacity.max(steady);
    let state = Arc::new(BoundedAudioRxState {
        inner: std::sync::Mutex::new(BoundedAudioRxInner {
            queue: VecDeque::with_capacity(burst),
            closed: false,
            dropped_stale: 0,
        }),
        notify: Notify::new(),
        sender_count: AtomicUsize::new(1),
        steady_capacity: steady,
        burst_capacity: burst,
    });
    (
        BoundedAudioRxSender {
            state: state.clone(),
        },
        BoundedAudioRxReceiver { state },
    )
}

struct MediaReceivers {
    audio_rx: BoundedAudioRxReceiver,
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

#[derive(Debug, Default, Clone, Copy)]
struct GamepadRxGenState {
    /// Unwrapped monotonic generation of the latest reliable `0x05` packet received (`0` before any).
    reliable_gen: u64,
    /// Unwrapped monotonic generation of the latest emitted gamepad packet (`0` before any).
    applied_gen: u64,
}

impl GamepadRxGenState {
    /// Evaluates cross-channel generation fencing for a `FastInputOp::GamepadState` packet.
    ///
    /// - Reliable `0x05`: advances unwrapped `reliable_gen`; drops if already applied speculatively
    ///   via `0x15` (`reliable_gen <= applied_gen`) so a delayed retransmission can never duplicate
    ///   an edge or overwrite fresher `0x15` analog stick motion; preserves `step == 0` fallback
    ///   analog packets when datagrams are unavailable (`reliable_gen == applied_gen`).
    /// - Unreliable `0x15`: accepts steady analog updates at the currently applied generation
    ///   (`diff == 0 && applied_gen > 0`) OR a contiguous single-step speculative edge (`diff == 1`
    ///   with lead `< 14`) so 5G `0x05` HOL stalls cannot delay button presses/releases while
    ///   non-contiguous jumps (e.g. dropped `A Down` followed by `A Up`) wait for reliable `0x05`
    ///   and 4-bit wraparound aliasing is structurally impossible.
    fn accept(&mut self, pkt_gen: u8, via_reliable_stream: bool) -> bool {
        if via_reliable_stream {
            let step = pkt_gen.wrapping_sub((self.reliable_gen & 0x0F) as u8) & 0x0F;
            if step == 0 {
                return self.reliable_gen >= self.applied_gen;
            }
            self.reliable_gen = self.reliable_gen.saturating_add(u64::from(step));
            if self.reliable_gen <= self.applied_gen {
                return false;
            }
            self.applied_gen = self.reliable_gen;
            true
        } else {
            let diff = pkt_gen.wrapping_sub((self.applied_gen & 0x0F) as u8) & 0x0F;
            if diff == 0 && self.applied_gen > 0 {
                true
            } else if diff == 1 && self.applied_gen.saturating_sub(self.reliable_gen) < 14 {
                self.applied_gen = self.applied_gen.saturating_add(1);
                true
            } else {
                false
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct LastGamepadWireState {
    buttons: u16,
    lx: f32,
    ly: f32,
    rx: f32,
    ry: f32,
    lt: u8,
    rt: u8,
    gen_val: u8,
}

impl LastGamepadWireState {
    fn analog_returned_to_zero(&self, lx: f32, ly: f32, rx: f32, ry: f32, lt: u8, rt: u8) -> bool {
        (self.lx != 0.0 && lx == 0.0)
            || (self.ly != 0.0 && ly == 0.0)
            || (self.rx != 0.0 && rx == 0.0)
            || (self.ry != 0.0 && ry == 0.0)
            || (self.lt != 0 && lt == 0)
            || (self.rt != 0 && rt == 0)
    }
}

struct FastInputRxState {
    rx: mpsc::Receiver<(FastInputPacket, bool)>,
    gamepad_gen_state: [GamepadRxGenState; GAMEPAD_MAX_SLOTS as usize],
    pointer_delta_tracker: PointerDeltaCumTracker,
}

/// Active bidirectional QUIC session (shared symmetric API for Mac Host and Android Client,
/// unified transparently across USB-C wired bridge, direct `quinn` QUIC, and `iroh` P2P).
pub struct VelaSession {
    conn: QuicConn,
    peer_auth_id: Option<String>,
    prefetched_control: Mutex<Option<ControlMessage>>,
    ctrl_send: Mutex<QuicSendStream>,
    ctrl_recv: Mutex<ControlFrameReader>,
    unlock_watch: Arc<std::sync::Mutex<unlock::UnlockWatch>>,
    fast_input_send: Mutex<Option<QuicSendStream>>,
    cursor_send: Mutex<Option<QuicSendStream>>,
    fast_input_dgram_seq: std::sync::Mutex<u32>,
    cursor_dgram_seq: std::sync::Mutex<u32>,
    peer_ext_version: Arc<AtomicU16>,
    last_audio_dgram_opus: std::sync::Mutex<Option<(u32, Bytes)>>,
    pointer_delta_dgram_sent: AtomicU32,
    pointer_delta_stream_sent: AtomicU32,
    last_stylus_flags: std::sync::Mutex<Option<u8>>,
    last_gamepad_state:
        std::sync::Mutex<[Option<LastGamepadWireState>; GAMEPAD_MAX_SLOTS as usize]>,
    #[allow(clippy::type_complexity)]
    last_cursor_state: std::sync::Mutex<Option<(bool, bool, u64, u32, u32)>>,
    congestion_tracker: std::sync::Mutex<p2p::MonotonicCongestionAccumulator>,
    send_video_state: Mutex<SendVideoState>,
    recv_video_order: Mutex<VideoReorderBuffer>,
    skipped_disposable_ids: std::sync::Mutex<VecDeque<(u32, u32)>>,
    latest_video_gop: Arc<AtomicU32>,
    media_rx: Mutex<MediaReceivers>,
    fast_input_rx: Mutex<FastInputRxState>,
    cursor_rx: Mutex<mpsc::Receiver<(CursorUpdateHeader, Bytes)>>,
    asset_rx: Mutex<mpsc::Receiver<(AssetFrameHeader, Bytes)>>,
    client_audio_rx: Mutex<mpsc::Receiver<(AudioFrameHeader, Bytes)>>,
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
    rtc_last_shard_at: Arc<std::sync::Mutex<Option<Instant>>>,
    rtc_quic_loss_state: std::sync::Mutex<(u64, u64, f64, Instant)>,
    path_epoch: Arc<AtomicU64>,
    last_path_identity: std::sync::Mutex<(PathIdentity, PathSwitchHysteresis)>,
    pending_stream_roam_idr: Arc<AtomicBool>,
    demux_task: tokio::task::AbortHandle,
    dgram_task: tokio::task::AbortHandle,
    rtc_pacer_task: tokio::task::AbortHandle,
    rtc_feedback_task: tokio::task::AbortHandle,
    usb_eof_task: Option<tokio::task::AbortHandle>,
    _usb_bridge: Option<UsbBridgeClient>,
    server_usb_bridge_peers: Option<UsbBridgePeerTracker>,
}

impl Drop for VelaSession {
    fn drop(&mut self) {
        self.rtc_cwnd_floor.store(0, Ordering::Relaxed);
        self.demux_task.abort();
        self.dgram_task.abort();
        self.rtc_pacer_task.abort();
        self.rtc_feedback_task.abort();
        if let Some(h) = self.usb_eof_task.take() {
            h.abort();
        }
        self.close();
    }
}

impl VelaSession {
    fn new(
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
        let (audio_tx, audio_rx) =
            bounded_audio_rx_channel(MAX_AUDIO_RX_QUEUE_PACKETS, MAX_AUDIO_RX_BURST_PACKETS);
        let (video_tx, video_rx) = mpsc::channel(64);
        let (still_tx, still_rx) = mpsc::channel(8);
        let (disposable_skip_tx, disposable_skip_rx) = mpsc::channel(64);
        let (fast_input_tx, fast_input_rx) = mpsc::channel::<(FastInputPacket, bool)>(256);
        let (cursor_tx, cursor_rx) = mpsc::channel(64);
        let (asset_tx, asset_rx) = mpsc::channel(16);
        let (client_audio_tx, client_audio_rx) = mpsc::channel(64);
        let (rtc_caps_tx, rtc_caps_rx) = mpsc::channel(8);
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
        let rtc_pacer_rate_bps = Arc::new(AtomicU64::new(
            rtc_sender
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pacer_rate_bps(),
        ));
        let rtc_receiver = Arc::new(std::sync::Mutex::new(rtc::RtcReceiverEngine::new(
            rtc_epoch,
        )));
        let rtc_pacer_notify = Arc::new(Notify::new());
        let rtc_pacer_queue_delay_ms = Arc::new(AtomicU32::new(0));
        let rtc_feedback_notify = Arc::new(Notify::new());
        let rtc_last_shard_at = Arc::new(std::sync::Mutex::new(None::<Instant>));
        let last_dgram_cursor_pos =
            Arc::new(std::sync::Mutex::new(None::<(Instant, f32, f32, u16)>));
        let dgram_video_tx = video_tx.clone();
        let dgram_audio_tx = audio_tx.clone();

        // Single concurrent uni-stream accept/demux loop: immediately spawns lightweight readers
        // per incoming uni-stream so a 200KB video IDR NEVER delays 20ms Opus audio (0x03/0x08),
        // CursorUpdate (0x06), FastInput (0x05), or low-priority BinaryAsset (0x07).
        let demux_conn = conn.clone();
        let demux_latest_gop = latest_video_gop.clone();
        let demux_rtc_sender = rtc_sender.clone();
        let demux_rtc_peer_capable = rtc_peer_capable.clone();
        let demux_pending_stream_roam_idr = pending_stream_roam_idr.clone();
        let uni_fast_input_tx = fast_input_tx.clone();
        let uni_cursor_tx = cursor_tx.clone();
        let uni_dgram_cursor_pos = last_dgram_cursor_pos.clone();
        let binary_asset_sem = Arc::new(tokio::sync::Semaphore::new(
            MAX_CONCURRENT_BINARY_ASSET_READS,
        ));
        let heavy_asset_sem = Arc::new(tokio::sync::Semaphore::new(
            MAX_CONCURRENT_HEAVY_ASSET_READS,
        ));
        let fast_input_sem = Arc::new(tokio::sync::Semaphore::new(
            MAX_CONCURRENT_FAST_INPUT_STREAMS,
        ));
        let cursor_update_sem = Arc::new(tokio::sync::Semaphore::new(
            MAX_CONCURRENT_CURSOR_UPDATE_STREAMS,
        ));
        let demux_handle = tokio::spawn(async move {
            loop {
                let mut uni = match demux_conn.accept_uni().await {
                    Ok(u) => u,
                    Err(_) => break,
                };
                let audio_tx = audio_tx.clone();
                let video_tx = video_tx.clone();
                let still_tx = still_tx.clone();
                let disposable_skip_tx = disposable_skip_tx.clone();
                let fast_input_tx = uni_fast_input_tx.clone();
                let cursor_tx = uni_cursor_tx.clone();
                let dgram_cursor_pos = uni_dgram_cursor_pos.clone();
                let asset_tx = asset_tx.clone();
                let client_audio_tx = client_audio_tx.clone();
                let rtc_caps_tx = rtc_caps_tx.clone();
                let demux_rtc_sender = demux_rtc_sender.clone();
                let demux_rtc_peer_capable = demux_rtc_peer_capable.clone();
                let demux_pending_stream_roam_idr = demux_pending_stream_roam_idr.clone();
                let latest_gop = demux_latest_gop.clone();
                let binary_asset_sem = binary_asset_sem.clone();
                let heavy_asset_sem = heavy_asset_sem.clone();
                let fast_input_sem = fast_input_sem.clone();
                let cursor_update_sem = cursor_update_sem.clone();
                tokio::spawn(async move {
                    let mut kind_byte = [0u8; 1];
                    if uni.read_exact(&mut kind_byte).await.is_err() {
                        return;
                    }
                    let Ok(kind) = UniStreamKind::try_from(kind_byte[0]) else {
                        uni.stop(0);
                        return;
                    };
                    match kind {
                        UniStreamKind::VideoFrame => {
                            let mut hdr_buf = [0u8; VideoFrameHeader::WIRE_LEN];
                            if uni.read_exact(&mut hdr_buf).await.is_err() {
                                return;
                            }
                            let Ok(header) = VideoFrameHeader::decode_body(&hdr_buf) else {
                                return;
                            };
                            let min_gop = latest_gop.load(Ordering::Acquire);
                            if !header.is_keyframe() && header.gop_id < min_gop {
                                uni.stop(0);
                                return;
                            }
                            match uni.read_to_end(MAX_MEDIA_FRAME_BYTES).await {
                                Ok(body) => {
                                    let _ = video_tx.send((header, Bytes::from(body))).await;
                                }
                                Err(_) => {
                                    // If a disposable non-reference frame stream was reset mid-flight,
                                    // notify the reorder buffer immediately for 0ms zero-stall skip.
                                    if header.is_disposable() {
                                        let _ = disposable_skip_tx
                                            .try_send((header.gop_id, header.frame_id));
                                    }
                                }
                            }
                        }
                        UniStreamKind::StillFrame => {
                            if still_tx.is_closed() || still_tx.capacity() == 0 {
                                uni.stop(0);
                                return;
                            }
                            let mut hdr_buf = [0u8; StillFrameHeader::WIRE_LEN];
                            if uni.read_exact(&mut hdr_buf).await.is_err() {
                                return;
                            }
                            let Ok(header) = StillFrameHeader::decode_body(&hdr_buf) else {
                                uni.stop(0);
                                return;
                            };
                            let Ok(body) = uni.read_to_end(MAX_MEDIA_FRAME_BYTES).await else {
                                uni.stop(0);
                                return;
                            };
                            if still_tx.try_send((header, Bytes::from(body))).is_err() {
                                uni.stop(0);
                            }
                        }
                        UniStreamKind::AudioFrame => {
                            let mut hdr_buf = [0u8; AudioFrameHeader::WIRE_LEN];
                            if uni.read_exact(&mut hdr_buf).await.is_err() {
                                return;
                            }
                            let Ok(header) = AudioFrameHeader::decode_body(&hdr_buf) else {
                                return;
                            };
                            let Ok(body) = uni.read_to_end(MAX_AUDIO_FRAME_BYTES).await else {
                                uni.stop(0);
                                return;
                            };
                            audio_tx.push_fresh((header, Bytes::from(body)));
                        }
                        UniStreamKind::FastInput => {
                            let Ok(_fast_permit) = fast_input_sem.try_acquire_owned() else {
                                uni.stop(0);
                                return;
                            };
                            let mut buf = [0u8; FastInputPacket::WIRE_LEN];
                            while uni.read_exact(&mut buf).await.is_ok() {
                                if let Ok(pkt) = FastInputPacket::decode(&buf) {
                                    // Reliable `0x05` carries cumulative `PointerDelta`, scroll,
                                    // button/contact transitions, and stick/trigger zero releases;
                                    // apply natural backpressure rather than silently dropping.
                                    if fast_input_tx.send((pkt, true)).await.is_err() {
                                        uni.stop(0);
                                        break;
                                    }
                                }
                            }
                        }
                        UniStreamKind::CursorUpdate => {
                            let Ok(_cursor_permit) = cursor_update_sem.try_acquire_owned() else {
                                uni.stop(0);
                                return;
                            };
                            let mut hdr_buf = [0u8; CursorUpdateHeader::WIRE_LEN];
                            while uni.read_exact(&mut hdr_buf).await.is_ok() {
                                let Ok(mut hdr) = CursorUpdateHeader::decode_body(&hdr_buf) else {
                                    uni.stop(0);
                                    break;
                                };
                                let img_len = hdr.img_len as usize;
                                if img_len > MAX_CURSOR_IMAGE_BYTES {
                                    uni.stop(0);
                                    break;
                                }
                                let png = if img_len > 0 {
                                    let mut img = Vec::new();
                                    if read_exact_into_incremental(&mut uni, &mut img, img_len)
                                        .await
                                        .is_err()
                                    {
                                        uni.stop(0);
                                        break;
                                    }
                                    Bytes::from(img)
                                } else {
                                    Bytes::new()
                                };
                                // Prevent a retransmitted `0x06` PNG shape packet (or an earlier
                                // `0x06` settle anchor delayed by WAN/5G QUIC loss/PTO) from
                                // pulling the cursor backward over a fresher `0x16` datagram:
                                // - `!png.is_empty() && hdr.visible`: preserve live `0x16` coords
                                //   for up to 1,500ms while applying the new PNG sprite.
                                // - `png.is_empty() && hdr.visible`: preserve `0x16` whenever
                                //   `decho` is monotonically newer than `hdr.input_echo_seq` OR
                                //   `< 45ms` has elapsed (within the 1,500ms staleness cap).
                                // - `!hdr.visible`, `> 1,500ms`, or caught-up settle (`>= decho`
                                //   AND `>= 45ms`): accept `hdr` and clear `dgram_cursor_pos`.
                                {
                                    let mut pos_guard =
                                        dgram_cursor_pos.lock().unwrap_or_else(|e| e.into_inner());
                                    reconcile_reliable_cursor_with_datagram(
                                        &mut hdr,
                                        !png.is_empty(),
                                        &mut pos_guard,
                                        Instant::now(),
                                    );
                                }
                                match cursor_tx.try_send((hdr, png)) {
                                    Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
                                    Err(mpsc::error::TrySendError::Closed(_)) => {
                                        uni.stop(0);
                                        break;
                                    }
                                }
                            }
                        }
                        UniStreamKind::BinaryAsset => {
                            let mut hdr_buf = [0u8; AssetFrameHeader::WIRE_LEN];
                            if uni.read_exact(&mut hdr_buf).await.is_err() {
                                return;
                            }
                            let Ok(header) = AssetFrameHeader::decode_body(&hdr_buf) else {
                                uni.stop(0);
                                return;
                            };
                            let payload_len = header.payload_len as usize;
                            if payload_len > MAX_BINARY_ASSET_BYTES {
                                uni.stop(0);
                                return;
                            }
                            if asset_tx.is_closed() || asset_tx.capacity() == 0 {
                                uni.stop(0);
                                return;
                            }
                            let Ok(_asset_permit) = binary_asset_sem.try_acquire_owned() else {
                                uni.stop(0);
                                return;
                            };
                            let _heavy_permit = if payload_len > BINARY_ASSET_HEAVY_THRESHOLD_BYTES
                            {
                                match heavy_asset_sem.try_acquire_owned() {
                                    Ok(p) => Some(p),
                                    Err(_) => {
                                        uni.stop(0);
                                        return;
                                    }
                                }
                            } else {
                                None
                            };
                            let mut body = Vec::new();
                            if payload_len > 0
                                && read_exact_into_incremental(&mut uni, &mut body, payload_len)
                                    .await
                                    .is_err()
                            {
                                uni.stop(0);
                                return;
                            }
                            if asset_tx.try_send((header, Bytes::from(body))).is_err() {
                                uni.stop(0);
                            }
                        }
                        UniStreamKind::ClientAudioFrame => {
                            if client_audio_tx.is_closed() || client_audio_tx.capacity() == 0 {
                                uni.stop(0);
                                return;
                            }
                            let mut hdr_buf = [0u8; AudioFrameHeader::WIRE_LEN];
                            if uni.read_exact(&mut hdr_buf).await.is_err() {
                                return;
                            }
                            let Ok(header) = AudioFrameHeader::decode_body(&hdr_buf) else {
                                uni.stop(0);
                                return;
                            };
                            let Ok(body) = uni.read_to_end(MAX_AUDIO_FRAME_BYTES).await else {
                                uni.stop(0);
                                return;
                            };
                            if client_audio_tx
                                .try_send((header, Bytes::from(body)))
                                .is_err()
                            {
                                uni.stop(0);
                            }
                        }
                        UniStreamKind::RtcCapabilities => {
                            let mut hdr_buf = [0u8; RtcCapabilitiesHeader::WIRE_LEN];
                            if uni.read_exact(&mut hdr_buf).await.is_err() {
                                uni.stop(0);
                                return;
                            }
                            let Ok(caps) = RtcCapabilitiesHeader::decode_body(&hdr_buf) else {
                                uni.stop(0);
                                return;
                            };
                            let (capable, exited_needs_idr) = {
                                let mut sender =
                                    demux_rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
                                sender.set_peer_capabilities(
                                    caps.version,
                                    caps.max_datagram_bytes,
                                    caps.fec_schemes,
                                    caps.adaptive_enabled,
                                );
                                (
                                    sender.router().is_peer_rtc_capable(),
                                    sender.take_pending_stream_exit_idr(),
                                )
                            };
                            if exited_needs_idr {
                                demux_pending_stream_roam_idr.store(true, Ordering::Release);
                            }
                            demux_rtc_peer_capable.store(capable, Ordering::Release);
                            let _ = rtc_caps_tx.try_send(caps);
                        }
                    }
                });
            }
        });

        // Concurrent QUIC unreliable datagram receive loop for 120Hz coalesced pointer/stylus
        // motion, position-only cursor updates, and `vela-rtc` FEC video shards / TWCC+NACK feedback.
        let dgram_conn = conn.clone();
        let dgram_rtc_sender = rtc_sender.clone();
        let dgram_rtc_active_mode = rtc_active_mode.clone();
        let dgram_rtc_pacer_rate_bps = rtc_pacer_rate_bps.clone();
        let dgram_rtc_receiver = rtc_receiver.clone();
        let dgram_pacer_notify = rtc_pacer_notify.clone();
        let dgram_fb_notify = rtc_feedback_notify.clone();
        let dgram_last_shard = rtc_last_shard_at.clone();
        let dgram_cursor_pos = last_dgram_cursor_pos.clone();
        let dgram_path_epoch = path_epoch.clone();
        let dgram_handle = tokio::spawn(async move {
            let mut last_fast_seq: Option<u32> = None;
            let mut last_cursor_seq: Option<u32> = None;
            let mut last_audio_seq: Option<u32> = None;
            while let Ok(dgram) = dgram_conn.read_datagram().await {
                let Some(&kind_byte) = dgram.first() else {
                    continue;
                };
                match DatagramKind::try_from(kind_byte) {
                    Ok(DatagramKind::FastInput) => {
                        if let Ok(dg) = FastInputDatagram::decode(&dgram)
                            && is_newer_dgram_seq(dg.seq, last_fast_seq)
                        {
                            last_fast_seq = Some(dg.seq);
                            let _ = fast_input_tx.try_send((dg.packet, false));
                        }
                    }
                    Ok(DatagramKind::CursorPosition) => {
                        if let Ok(dg) = CursorPositionDatagram::decode(&dgram)
                            && is_newer_dgram_seq(dg.seq, last_cursor_seq)
                        {
                            last_cursor_seq = Some(dg.seq);
                            {
                                let mut pos_guard =
                                    dgram_cursor_pos.lock().unwrap_or_else(|e| e.into_inner());
                                if dg.header.visible {
                                    *pos_guard = Some((
                                        Instant::now(),
                                        dg.header.x_norm,
                                        dg.header.y_norm,
                                        dg.header.input_echo_seq,
                                    ));
                                } else {
                                    *pos_guard = None;
                                }
                            }
                            let _ = cursor_tx.try_send((dg.header, Bytes::new()));
                        }
                    }
                    Ok(DatagramKind::VideoShard) => {
                        let now = Instant::now();
                        *dgram_last_shard.lock().unwrap_or_else(|e| e.into_inner()) = Some(now);
                        let (reassembled, fb_dgram) = {
                            let mut rx =
                                dgram_rtc_receiver.lock().unwrap_or_else(|e| e.into_inner());
                            let frame = rx.on_shard_bytes(dgram, now).ok().flatten();
                            let fb = rx
                                .poll_feedback_datagram(now, dgram_conn.rtt())
                                .ok()
                                .flatten();
                            (frame, fb)
                        };
                        if let Some(fb) = fb_dgram {
                            let _ = dgram_conn.send_datagram(fb);
                        }
                        dgram_fb_notify.notify_one();
                        if let Some(frame) = reassembled {
                            match dgram_video_tx.try_send((frame.header, frame.payload)) {
                                Ok(()) => {}
                                Err(mpsc::error::TrySendError::Full(item)) => {
                                    let _ = dgram_video_tx.send(item).await;
                                }
                                Err(mpsc::error::TrySendError::Closed(_)) => {}
                            }
                        }
                    }
                    Ok(DatagramKind::VideoFeedback) => {
                        if let Ok(fb) = VideoFeedbackDatagram::decode(&dgram) {
                            let fb_epoch = dgram_path_epoch.load(Ordering::Acquire);
                            let (has_pending, active_rtc, pacing_bps) = {
                                let mut sender =
                                    dgram_rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
                                let _ = sender.on_feedback_for_epoch(
                                    fb_epoch,
                                    &fb,
                                    Instant::now(),
                                    dgram_conn.rtt(),
                                );
                                (
                                    sender.next_send_deadline().is_some(),
                                    sender.video_transport_mode()
                                        == rtc::VideoTransportMode::VelaRtc,
                                    sender.pacer_rate_bps(),
                                )
                            };
                            dgram_rtc_active_mode.store(active_rtc, Ordering::Relaxed);
                            dgram_rtc_pacer_rate_bps.store(pacing_bps, Ordering::Relaxed);
                            if has_pending {
                                dgram_pacer_notify.notify_one();
                            }
                        }
                    }
                    Ok(DatagramKind::AudioFrame) => {
                        if let Ok(dg) = AudioFrameDatagram::decode_bytes(dgram)
                            && is_newer_dgram_seq(dg.seq, last_audio_seq)
                        {
                            // Zero-RTT redundancy recovery: whenever >=1 packet was dropped
                            // (`gap in 2..=64`) and `prev_opus` is present, emit the recovered
                            // `seq - 1` frame ahead of `curr_opus` in exact seq order (recovers
                            // 1-packet drops completely and cuts 2+ burst drops by 1 frame).
                            if let Some(prev_seq) = last_audio_seq {
                                let gap = dg.seq.wrapping_sub(prev_seq);
                                if (2..=64).contains(&gap) && dg.has_prev() {
                                    dgram_audio_tx.push_fresh((
                                        dg.prev_audio_frame_header(),
                                        dg.prev_opus.clone(),
                                    ));
                                }
                            }
                            last_audio_seq = Some(dg.seq);
                            dgram_audio_tx.push_fresh((dg.to_audio_frame_header(), dg.curr_opus));
                        }
                    }
                    Err(_) => {}
                }
            }
        });

        // Background `vela-rtc` Micro-Burst pacer loop: sleeps completely idle (0 wakeups) on LAN
        // `StreamPerFrame` sessions, waking only when `VelaRtc` enqueues video shards or urgent NACKs.
        let pacer_conn = conn.clone();
        let pacer_sender = rtc_sender.clone();
        let pacer_active_mode = rtc_active_mode.clone();
        let pacer_rate_bps_atomic = rtc_pacer_rate_bps.clone();
        let pacer_notify = rtc_pacer_notify.clone();
        let pacer_delay_ms = rtc_pacer_queue_delay_ms.clone();
        let pacer_cwnd_floor = rtc_cwnd_floor.clone();
        let rtc_pacer_handle = tokio::spawn(async move {
            loop {
                if pacer_conn.is_closed() {
                    pacer_delay_ms.store(0, Ordering::Relaxed);
                    pacer_cwnd_floor.store(0, Ordering::Relaxed);
                    break;
                }
                // Protect `FastInput (0x15)` / `CursorPosition (0x16)` / `VideoFeedback (0x18)`
                // AND prevent `noq-proto` 12 KB bursts inside QUIC's raw FIFO datagram buffer.
                let queue_cap = compute_video_datagram_queue_cap_bytes(pacer_conn.cwnd_bytes());
                let min_free = QUIC_DATAGRAM_BUFFER_BYTES.saturating_sub(queue_cap);
                let free_space = pacer_conn.datagram_send_buffer_space();
                if free_space < min_free {
                    let active_rtc = pacer_active_mode.load(Ordering::Relaxed);
                    let pacing_bps = pacer_rate_bps_atomic.load(Ordering::Relaxed);
                    pacer_cwnd_floor.store(
                        if active_rtc {
                            compute_rtc_cwnd_floor_bytes(pacing_bps, pacer_conn.rtt())
                        } else {
                            0
                        },
                        Ordering::Relaxed,
                    );
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    continue;
                }
                let max_batch =
                    ((free_space - min_free) / vela_protocol::RTC_MAX_DATAGRAM_BYTES).clamp(1, 16);
                let (active_rtc, pacing_bps, ready_dgrams, next_deadline, queued_delay_ms) = {
                    let mut sender = pacer_sender.lock().unwrap_or_else(|e| e.into_inner());
                    let active = sender.video_transport_mode() == rtc::VideoTransportMode::VelaRtc;
                    let bps = sender.pacer_rate_bps();
                    let now = Instant::now();
                    let mut batch = Vec::new();
                    while batch.len() < max_batch {
                        match sender.poll_next_datagram(now) {
                            Ok(Some(dg)) => batch.push(dg),
                            Ok(None) | Err(_) => break,
                        }
                    }
                    let deadline = sender.next_send_deadline();
                    let delay_ms = sender.pacer_queue_delay_ms();
                    (active, bps, batch, deadline, delay_ms)
                };
                pacer_active_mode.store(active_rtc, Ordering::Relaxed);
                pacer_rate_bps_atomic.store(pacing_bps, Ordering::Relaxed);
                pacer_cwnd_floor.store(
                    if active_rtc {
                        compute_rtc_cwnd_floor_bytes(pacing_bps, pacer_conn.rtt())
                    } else {
                        0
                    },
                    Ordering::Relaxed,
                );
                pacer_delay_ms.store(queued_delay_ms, Ordering::Relaxed);

                for dg in ready_dgrams {
                    if pacer_conn.send_datagram(dg).is_err() && pacer_conn.is_closed() {
                        return;
                    }
                }

                match next_deadline {
                    Some(deadline) => {
                        let now = Instant::now();
                        if deadline <= now {
                            tokio::task::yield_now().await;
                        } else {
                            tokio::select! {
                                _ = pacer_notify.notified() => {}
                                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {}
                            }
                        }
                    }
                    None => {
                        pacer_notify.notified().await;
                    }
                }
            }
        });

        // Background `vela-rtc` receiver feedback timer: sleeps completely idle until `0x17` shards
        // arrive, then drives periodic NACK/PLI/TWCC timers even during sender pauses or tail loss.
        let fb_conn = conn.clone();
        let fb_receiver = rtc_receiver.clone();
        let fb_notify = rtc_feedback_notify;
        let fb_last_shard = rtc_last_shard_at.clone();
        let rtc_feedback_handle = tokio::spawn(async move {
            loop {
                if fb_conn.is_closed() {
                    break;
                }
                let is_active = fb_last_shard
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(1));
                if !is_active {
                    fb_notify.notified().await;
                    continue;
                }
                tokio::select! {
                    _ = fb_notify.notified() => {}
                    _ = tokio::time::sleep(Duration::from_millis(10)) => {}
                }
                if fb_conn.is_closed() {
                    break;
                }
                let fb_dgram = {
                    let mut rx = fb_receiver.lock().unwrap_or_else(|e| e.into_inner());
                    rx.poll_feedback_datagram(Instant::now(), fb_conn.rtt())
                        .ok()
                        .flatten()
                };
                if let Some(fb) = fb_dgram {
                    let _ = fb_conn.send_datagram(fb);
                }
            }
        });

        Self {
            conn,
            peer_auth_id,
            prefetched_control: Mutex::new(prefetched_control),
            ctrl_send: Mutex::new(ctrl_send),
            ctrl_recv: Mutex::new(ControlFrameReader::new(ctrl_recv)),
            unlock_watch: Arc::default(),
            fast_input_send: Mutex::new(None),
            cursor_send: Mutex::new(None),
            fast_input_dgram_seq: std::sync::Mutex::new(1),
            cursor_dgram_seq: std::sync::Mutex::new(1),
            peer_ext_version: Arc::new(AtomicU16::new(0)),
            last_audio_dgram_opus: std::sync::Mutex::new(None),
            pointer_delta_dgram_sent: AtomicU32::new(0),
            pointer_delta_stream_sent: AtomicU32::new(0),
            last_stylus_flags: std::sync::Mutex::new(None),
            last_gamepad_state: std::sync::Mutex::new([None; GAMEPAD_MAX_SLOTS as usize]),
            last_cursor_state: std::sync::Mutex::new(None),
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
            rtc_last_shard_at,
            rtc_quic_loss_state: std::sync::Mutex::new((0, 0, 0.0, Instant::now())),
            path_epoch,
            last_path_identity: std::sync::Mutex::new((
                initial_path_identity,
                PathSwitchHysteresis::default(),
            )),
            pending_stream_roam_idr,
            demux_task: demux_handle.abort_handle(),
            dgram_task: dgram_handle.abort_handle(),
            rtc_pacer_task: rtc_pacer_handle.abort_handle(),
            rtc_feedback_task: rtc_feedback_handle.abort_handle(),
            usb_eof_task: None,
            _usb_bridge: None,
            server_usb_bridge_peers: None,
        }
    }

    fn attach_usb_bridge(&mut self, bridge: UsbBridgeClient) {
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
        let pacing_bps = {
            let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            sender.seed_cold_start(kbps, fps, now);
            sender.pacer_rate_bps()
        };
        self.rtc_pacer_rate_bps.store(pacing_bps, Ordering::Relaxed);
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
        let (reset, active_rtc, pacing_bps) = {
            let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            let reset = sender.on_path_changed(
                new_epoch,
                policy.initial_bitrate_kbps,
                policy.initial_fps,
                now,
            );
            (
                reset,
                sender.video_transport_mode() == rtc::VideoTransportMode::VelaRtc,
                sender.pacer_rate_bps(),
            )
        };
        self.rtc_active_mode.store(active_rtc, Ordering::Relaxed);
        self.rtc_pacer_rate_bps.store(pacing_bps, Ordering::Relaxed);
        if !reset {
            return None;
        }
        self.rtc_receiver
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reset_on_roam(now);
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
        let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
        sender.set_peer_capabilities(version, max_datagram_bytes, fec_schemes, adaptive_enabled);
        if sender.take_pending_stream_exit_idr() {
            self.pending_stream_roam_idr.store(true, Ordering::Release);
        }
        self.rtc_peer_capable
            .store(sender.router().is_peer_rtc_capable(), Ordering::Release);
    }

    /// Returns `true` once the remote peer has advertised compatible `vela-rtc` capabilities
    /// (via `0x09` `UniStreamKind::RtcCapabilities` or Stream-0 `RtcMediaCapabilities`).
    pub fn is_rtc_peer_capable(&self) -> bool {
        self.rtc_peer_capable.load(Ordering::Acquire)
    }

    /// Overrides the `vela-rtc` path routing policy (`Auto`, `ForceStream`, `ForceRtcIfNegotiated`).
    pub fn set_rtc_routing_policy(&self, policy: rtc::RtcRoutingPolicy) {
        let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
        sender.set_routing_policy(policy);
        if sender.take_pending_stream_exit_idr() {
            self.pending_stream_roam_idr.store(true, Ordering::Release);
        }
    }

    /// Updates the unified maximum bitrate & frame-rate caps across BOTH `StreamPerFrame` and
    /// `VelaRtc` (preserving any active `ultra_low_rtt_floor_kbps` boost) and returns the
    /// effective `(max_kbps, max_fps)`.
    pub fn set_abr_caps(&self, max_kbps: u32, max_fps: u8) -> (u32, u8) {
        self.rtc_sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_target_caps(max_kbps, max_fps)
    }

    /// Sets or clears the unified ultra-low-RTT / USB-C bitrate ceiling floor (e.g. `45_000` kbps)
    /// across both `StreamPerFrame` and `VelaRtc`, returning the effective `(max_kbps, max_fps)`.
    pub fn set_abr_ultra_low_rtt_floor_kbps(&self, floor_kbps: u32) -> (u32, u8) {
        self.rtc_sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_ultra_low_rtt_floor_kbps(floor_kbps)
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
        self.rtc_sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_audio_bitrate_kbps(kbps);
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
        self.rtc_sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_stream_sample(Instant::now(), sample, ref_stalled)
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
        self.rtc_sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_stream_sample_for_epoch(epoch, Instant::now(), sample, ref_stalled)
    }

    /// Returns the single authoritative `AbrAction` for whichever transport mode is currently active.
    pub fn current_abr_action(&self) -> AbrAction {
        self.rtc_sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current_abr_action()
    }

    /// Explicitly seeds the unified rate controller and pacer to `(kbps, fps)` immediately.
    pub fn seed_abr_rate(&self, kbps: u32, fps: u8) {
        let pacing_bps = {
            let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            sender.seed_rate(kbps, fps, Instant::now());
            sender.pacer_rate_bps()
        };
        self.rtc_pacer_rate_bps.store(pacing_bps, Ordering::Relaxed);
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
        let res = self.conn.rebind_network().await;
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
        let (active_rtc, pacing_bps) = {
            let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
            sender.on_path_changed(
                new_epoch,
                policy.initial_bitrate_kbps,
                policy.initial_fps,
                now,
            );
            (
                sender.video_transport_mode() == rtc::VideoTransportMode::VelaRtc,
                sender.pacer_rate_bps(),
            )
        };
        self.rtc_active_mode.store(active_rtc, Ordering::Relaxed);
        self.rtc_pacer_rate_bps.store(pacing_bps, Ordering::Relaxed);
        self.rtc_receiver
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reset_on_roam(now);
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
        self.unlock_watch.lock().unwrap().cancel();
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
        let encoded = encode_control(msg)?;
        let mut send = self.ctrl_send.lock().await;
        if let ControlMessage::UnlockSessionRequest { request_id, .. } = msg {
            self.unlock_watch.lock().unwrap().prepare(*request_id);
            send.write_all(&encoded).await?;
            unlock::UnlockWatch::start(&self.unlock_watch, &self.conn);
            return Ok(());
        }
        send.write_all(&encoded).await
    }

    /// Receives the next Stream-0 control message.
    ///
    /// Natively cancel-safe: partial header/body bytes read from Stream 0 are preserved inside
    /// `ctrl_recv`, so dropping the returned future inside `tokio::select!` or `tokio::time::timeout`
    /// never loses bytes or corrupts Stream-0 framing.
    pub async fn recv_control(&self) -> Result<ControlMessage, TransportError> {
        if let Some(prefetched) = self.prefetched_control.lock().await.take() {
            if let ControlMessage::ProtocolExtensionCapabilities { version, .. } = &prefetched {
                self.set_peer_ext_version(*version);
            }
            return Ok(prefetched);
        }
        let mut recv = self.ctrl_recv.lock().await;
        match recv.read_frame().await {
            Ok(msg) => {
                if let ControlMessage::ProtocolExtensionCapabilities { version, .. } = &msg {
                    self.set_peer_ext_version(*version);
                }
                unlock::UnlockWatch::observe(&self.unlock_watch, &msg);
                Ok(msg)
            }
            Err(err) => {
                if let Some((code, reason)) = self.conn.application_close_detail() {
                    if code == 401 {
                        return Err(TransportError::Unauthorized(format!(
                            "host rejected connection (401: {reason})"
                        )));
                    }
                    if code == 0 && matches!(reason.as_str(), "session handoff" | "server shutdown")
                    {
                        return Err(TransportError::PeerShutdown(reason));
                    }
                    if code != 0 {
                        return Err(TransportError::Tls(format!(
                            "peer closed connection ({code}: {reason})"
                        )));
                    }
                }
                if self.unlock_watch.lock().unwrap().timed_out {
                    return Err(TransportError::UnlockProbeTimeout);
                }
                Err(err)
            }
        }
    }

    /// Sends one encoded video frame either via the path-adaptive `vela-rtc` FEC+pacer datagram
    /// engine (when peer negotiated `RtcMediaCapabilities` and WAN/5G routing is active) or via the
    /// zero-tax QUIC Stream-per-Frame path with GOP-epoch fencing. Returns `Ok(true)` when a PLI
    /// or reference-frame stall requests a fresh keyframe for the active GOP.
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
            let rtt = if self.is_via_usb_bridge() && raw_rtt == QUIC_INITIAL_RTT {
                Duration::from_millis(1)
            } else {
                raw_rtt
            };
            let conn_max_dgram = self.conn.max_datagram_size();
            let quic_loss_rate = self.sample_quic_loss_rate(now);
            let (step, active_rtc, pacing_bps, exited_rtc_needs_idr) = {
                let mut sender = self.rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
                let prev_mode = sender.video_transport_mode();
                let mode =
                    sender.evaluate_mode_with_seed(now, rtt, quic_loss_rate, conn_max_dgram, None);
                let entered_rtc = prev_mode == rtc::VideoTransportMode::StreamPerFrame
                    && mode == rtc::VideoTransportMode::VelaRtc;
                let active = mode == rtc::VideoTransportMode::VelaRtc;
                let exited_needs_idr = !active && sender.take_pending_stream_exit_idr();
                if entered_rtc && !header.is_keyframe() {
                    // Abort of prior in-flight StreamPerFrame streams means a mid-GOP P-frame on
                    // VelaRtc would trigger a receiver reference-frame gap; fence on a clean IDR.
                    sender.arm_handoff_idr();
                }
                let bps = sender.pacer_rate_bps();
                let step = if active {
                    match sender.prepare_frame_snapshot(&header, payload.len(), now) {
                        rtc::FramePrepareDecision::Skip { needs_idr } => RtcSnapshotStep::Skip {
                            needs_idr,
                            pacer_delay_ms: sender.pacer_queue_delay_ms(),
                            cwnd_floor: compute_rtc_cwnd_floor_bytes(bps, rtt),
                            entered_rtc,
                        },
                        rtc::FramePrepareDecision::Prepare(snapshot) => RtcSnapshotStep::Prepare {
                            snapshot,
                            entered_rtc,
                        },
                    }
                } else {
                    RtcSnapshotStep::UseStream
                };
                (step, active, bps, exited_needs_idr)
            };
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

                    // Run `shard_frame_with_fec` completely outside `self.rtc_sender`.
                    // Offload heavy FEC parity blocks to `spawn_blocking` with a bounded
                    // per-session permit; keep zero-parity and small P-frames inline.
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

                    let commit_now = Instant::now();
                    let commit_rtt = self.conn.rtt();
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
                        let active =
                            sender.video_transport_mode() == rtc::VideoTransportMode::VelaRtc;
                        let exited_needs_idr = !active
                            && (sender.take_pending_stream_exit_idr()
                                || (!outcome.is_committed() && !header.is_disposable()));
                        let bps = sender.pacer_rate_bps();
                        let floor = if active {
                            compute_rtc_cwnd_floor_bytes(bps, commit_rtt)
                        } else {
                            0
                        };
                        let delay_ms = if active {
                            sender.pacer_queue_delay_ms()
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

        // Assign strictly decreasing priority per frame_id so QUIC finishes frame N before N+1
        // instead of round-robinning small P-frames ahead of a larger IDR/P-frame at 120fps.
        // Clamp below `i32::MAX / 2` so `StillFrame` (`-(i32::MAX / 2)`) stays strictly lower.
        let video_priority = -(header.frame_id.min((i32::MAX / 2 - 1) as u32) as i32);
        uni.set_priority(video_priority);
        let handle = tokio::spawn(async move {
            // `ResetOnDropStream` ensures that if this task is aborted (stalled disposable frame
            // or obsolete GOP), QUIC explicitly sends `RESET_STREAM(1)` instead of an implicit FIN.
            let mut guard = ResetOnDropStream::new(uni);
            if guard.write_all(&head).await.is_ok() && guard.write_all(&payload).await.is_ok() {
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

    /// Attempts to send an Opus audio frame as a redundant `0x19 AudioFrameDatagram` (`<= 1080 B`).
    /// Returns `Ok(true)` if sent via datagram, or `Ok(false)` if ineligible (legacy peer
    /// `ext_version < 3`, small datagram MTU, non-Opus codec, oversized payload, or datagram buffer
    /// full) so caller falls back cleanly to the reliable `0x03` uni-stream.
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

    /// Sends one encoded audio packet: upgrades Opus packets to zero-HOL redundant `0x19`
    /// datagrams when `peer_ext_version >= 3 && max_datagram >= 1080`, falling back cleanly to
    /// its own high-priority unidirectional QUIC stream (`0x03`) otherwise.
    pub async fn send_audio_frame(
        &self,
        header: AudioFrameHeader,
        payload: Bytes,
    ) -> Result<(), TransportError> {
        self.send_audio_frame_with_cadence(header, payload, false)
            .await
    }

    /// Like [`Self::send_audio_frame`], tagging `AUDIO_DGRAM_FLAG_FRAME_10MS` when `frame_10ms`
    /// is `true` so `0x19` redundancy recovery computes exact 10ms `prev_opus` timestamps.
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
        if self.try_send_audio_datagram(header, &payload, frame_10ms)? {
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

    /// Sends one encoded Client -> Host virtual-microphone audio packet on its own high-priority
    /// unidirectional QUIC stream (`UniStreamKind::ClientAudioFrame = 0x08`).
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
        let mut head = BytesMut::with_capacity(1 + AudioFrameHeader::WIRE_LEN);
        header.encode_client_audio(&mut head);
        let mut uni = self.conn.open_uni().await?;
        uni.set_priority(i32::MAX);
        uni.write_all(&head).await?;
        uni.write_all(&payload).await?;
        uni.finish();
        Ok(())
    }

    /// Receives the next Client -> Host virtual-microphone audio packet (`0x08`).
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

    /// Sends a fixed 24-byte `FastInputPacket`:
    /// - Idempotent high-rate `PointerMove` (absolute), cumulative `PointerDelta` carrying
    ///   `POINTER_DELTA_FLAG_CUMULATIVE` (zero-HOL loss-recovering relative mouse/trackpad motion),
    ///   steady-state `Stylus` motion, and steady-button analog `GamepadState` motion use
    ///   sequence-numbered QUIC unreliable datagrams (`0x15`) when supported by the peer, falling
    ///   back gracefully to the reliable `0x05` uni-stream when datagrams are disabled.
    /// - Legacy non-cumulative `PointerDelta`, stylus contact/button flag transitions, `Scroll`
    ///   events, and `GamepadState` button-mask transitions or `GAMEPAD_FLAG_RELIABLE_EDGE`
    ///   packets stay on the reliable `0x05` uni-stream.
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
        // Helper closure: synchronously assigns monotonic `0x15` seq + enqueues datagram.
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
    /// Enforces cross-channel gamepad generation fencing so a delayed unreliable `0x15` non-zero
    /// stick datagram arriving after a newer reliable `0x05` release-to-zero edge is strictly
    /// dropped, and resolves lossless gap-recovered `(dx, dy)` for cumulative `PointerDelta`
    /// datagrams (updating `f0, f1` while preserving `flags, aux, f2, f3` idempotently).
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
        let use_datagram = if png.is_empty() {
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
            *st = Some(next_state);
            steady_motion
        } else {
            *self
                .last_cursor_state
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(next_state);
            false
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

        let mut buf = BytesMut::with_capacity(CursorUpdateHeader::WIRE_LEN + png.len());
        hdr.encode(&mut buf);
        if !png.is_empty() {
            buf.extend_from_slice(&png);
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
        let rtc_rx_active = self
            .rtc_last_shard_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|t| t.elapsed() < Duration::from_secs(2));
        if rtc_rx_active || self.video_transport_mode() == rtc::VideoTransportMode::VelaRtc {
            let jitter = self
                .rtc_receiver
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .estimated_jitter();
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
                                let mut ids = self.skipped_disposable_ids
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

#[cfg(test)]
mod tests {
    use super::*;
    use vela_protocol::{
        InputEvent, Orientation, PROTOCOL_VERSION, StillFormat, VIDEO_FLAG_KEYFRAME, VideoCodec,
    };

    #[tokio::test]
    async fn quic_loopback_handshake_control_video_still_and_pinning() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let server_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept session");
            let msg = session.recv_control().await.expect("recv hello");
            assert!(matches!(msg, ControlMessage::Hello { .. }));

            session
                .send_control(&ControlMessage::HelloAck {
                    protocol_version: PROTOCOL_VERSION,
                    host_name: "TestMac".into(),
                    display_width: 1260,
                    display_height: 2800,
                    scale: 2,
                    orientation: Orientation::Portrait,
                    active_codec: VideoCodec::Hevc,
                })
                .await
                .unwrap();

            let text_msg = session.recv_control().await.expect("recv unicode text");
            match text_msg {
                ControlMessage::Input(InputEvent::TextCommit { text, .. }) => {
                    assert_eq!(text, "你好 Vela ⛵");
                }
                other => panic!("unexpected control: {other:?}"),
            }

            // Send an IDR video frame + a 4:4:4 lossless WebP still frame
            let needs_idr = session
                .send_video_frame(
                    VideoFrameHeader {
                        gop_id: 1,
                        frame_id: 1,
                        pts_us: 1000,
                        width: 1260,
                        height: 2800,
                        codec: VideoCodec::Hevc,
                        flags: VIDEO_FLAG_KEYFRAME,
                    },
                    Bytes::from_static(b"\x00\x00\x00\x01FAKE_HEVC_IDR"),
                )
                .await
                .unwrap();
            assert!(!needs_idr);

            session
                .send_still_frame(
                    StillFrameHeader {
                        gop_id: 1,
                        frame_id: 1,
                        width: 1260,
                        height: 2800,
                        format: StillFormat::WebP,
                    },
                    Bytes::from_static(b"RIFF....WEBPVP8L"),
                )
                .await
                .unwrap();

            // Wait briefly for client to drain
            tokio::time::sleep(Duration::from_millis(100)).await;
            server.close();
        });

        // Happy Eyeballs with 1 bogus port + real loopback address, pinned to exact server FP
        let (client, connected_addr, observed_fp) =
            connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                .await
                .expect("client connect");
        assert_eq!(connected_addr, addr);
        assert_eq!(observed_fp, fp);

        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "AndroidTest".into(),
                width: 1260,
                height: 2800,
                scale: 2,
                orientation: Orientation::Portrait,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();

        let ack = client.recv_control().await.unwrap();
        assert!(matches!(ack, ControlMessage::HelloAck { .. }));

        client
            .send_control(&ControlMessage::Input(InputEvent::TextCommit {
                text: "你好 Vela ⛵".into(),
                bracketed_paste_if_multiline: true,
            }))
            .await
            .unwrap();

        let mut got_video = false;
        let mut got_still = false;
        for _ in 0..2 {
            match client.recv_media().await.unwrap() {
                ReceivedMedia::Video { header, payload } => {
                    assert_eq!(header.gop_id, 1);
                    assert!(header.is_keyframe());
                    assert_eq!(&payload[..], b"\x00\x00\x00\x01FAKE_HEVC_IDR");
                    got_video = true;
                }
                ReceivedMedia::Still { header, payload } => {
                    assert_eq!(header.format, StillFormat::WebP);
                    assert_eq!(&payload[..], b"RIFF....WEBPVP8L");
                    got_still = true;
                }
                ReceivedMedia::Audio { .. } => {
                    panic!("unexpected audio frame in video/still test");
                }
            }
        }
        assert!(got_video && got_still);
        client.close();
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn pinned_cert_mismatch_is_rejected() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let wrong_fp = "00".repeat(32);

        let srv = tokio::spawn(async move {
            let _ = server.accept().await;
        });

        let err = connect_race(&[addr], Some(&wrong_fp), Duration::from_secs(2))
            .await
            .err()
            .expect("wrong fingerprint MUST fail TLS handshake");
        assert!(err.to_string().contains("failed") || err.to_string().contains("TLS"));
        srv.abort();
    }

    #[tokio::test]
    async fn server_accept_survives_failed_handshake_and_accepts_next_client() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let real_fp = server.fingerprint_hex();
        let wrong_fp = "ff".repeat(32);

        let srv_ref = server.clone();
        let srv_task = tokio::spawn(async move {
            let session = srv_ref
                .accept()
                .await
                .expect("accept must survive bad TLS handshake and accept the next valid client");
            let msg = session.recv_control().await.unwrap();
            assert!(matches!(msg, ControlMessage::Ping { ts_us: 42 }));
            session
                .send_control(&ControlMessage::Pong {
                    ts_us: 42,
                    rtt_us: 100,
                    fps: 60,
                    bitrate_kbps: 12_000,
                })
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        });

        // First client fails TLS pinning (mirrors aborted Happy Eyeballs loser or bad peer)
        assert!(
            connect_race(&[addr], Some(&wrong_fp), Duration::from_secs(2))
                .await
                .is_err()
        );

        // Second valid client must connect immediately without restarting server
        let (client, _, _) = connect_race(&[addr], Some(&real_fp), Duration::from_secs(2))
            .await
            .expect("second client must succeed after failed handshake");
        client
            .send_control(&ControlMessage::Ping { ts_us: 42 })
            .await
            .unwrap();
        let pong = client.recv_control().await.unwrap();
        assert!(matches!(pong, ControlMessage::Pong { ts_us: 42, .. }));
        client.close();
        srv_task.await.unwrap();
        server.close();
    }

    #[tokio::test]
    async fn server_concurrent_accept_supersedes_idle_client_immediately() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let srv_ref = server.clone();
        let srv_task = tokio::spawn(async move {
            let mut accepted = 0;
            while let Some(incoming) = srv_ref.accept_incoming().await {
                accepted += 1;
                tokio::spawn(async move {
                    if let Ok(sess) = incoming.accept().await
                        && let Ok(ControlMessage::Ping { ts_us }) = sess.recv_control().await
                    {
                        let _ = sess
                            .send_control(&ControlMessage::Pong {
                                ts_us,
                                rtt_us: 10,
                                fps: 60,
                                bitrate_kbps: 12_000,
                            })
                            .await;
                        // Keep session alive until client closes or drains Pong
                        let _ = sess.recv_control().await;
                    }
                });
                if accepted == 2 {
                    break;
                }
            }
        });

        // Client 1 connects and writes 1 message then hangs open (never disconnects)
        let (c1, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(2))
            .await
            .unwrap();
        c1.send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        let _ = c1.recv_control().await.unwrap();

        // Client 2 must connect immediately without waiting for c1's 20s idle timeout
        let (c2, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(2))
            .await
            .expect("client 2 must connect immediately while client 1 is still open");
        c2.send_control(&ControlMessage::Ping { ts_us: 2 })
            .await
            .unwrap();
        let pong = c2.recv_control().await.unwrap();
        assert!(matches!(pong, ControlMessage::Pong { ts_us: 2, .. }));

        c1.close();
        c2.close();
        srv_task.await.unwrap();
        server.close();
    }

    #[tokio::test]
    async fn quic_loopback_audio_frame_and_file_stream_sha256_roundtrip() {
        use vela_protocol::AudioCodec;

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let temp_root = std::env::temp_dir().join(format!(
            "vela_transport_test_{}_{}",
            std::process::id(),
            TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let src_dir = temp_root.join("src");
        let dst_dir = temp_root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();

        // Multi-chunk deterministic payload (~196 KiB -> spans >3 streaming 64 KiB chunks)
        let file_bytes: Vec<u8> = (0..(196 * 1024 + 37))
            .map(|i| ((i * 31 + 17) % 251) as u8)
            .collect();
        let src_file = src_dir.join("payload.bin");
        std::fs::write(&src_file, &file_bytes).unwrap();

        let expected_sha256 = {
            let mut h = Sha256::new();
            h.update(&file_bytes);
            let digest: [u8; 32] = h.finalize().into();
            format_fingerprint_hex(&digest)
        };

        let src_for_srv = src_file.clone();
        let expected_for_srv = expected_sha256.clone();
        let server_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept session");
            let ping = session.recv_control().await.expect("recv ping");
            assert!(matches!(ping, ControlMessage::Ping { ts_us: 777 }));

            // 1. Send an Opus audio frame on its own uni-stream
            let audio_hdr = AudioFrameHeader {
                seq: 77,
                pts_us: 123_456_789,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Opus,
            };
            session
                .send_audio_frame(audio_hdr, Bytes::from_static(b"FAKE_OPUS_20MS_FRAME"))
                .await
                .expect("send audio frame");

            // Reject oversized audio payload (>64 KiB) locally
            let huge = Bytes::from(vec![0xAA; MAX_AUDIO_FRAME_BYTES + 1]);
            assert!(session.send_audio_frame(audio_hdr, huge).await.is_err());

            // 2. Stream a multi-chunk file over secondary bidi stream (0x04)
            let (sent_bytes, sent_sha) = session
                .send_file_stream(9001, &src_for_srv)
                .await
                .expect("send file stream");
            assert_eq!(sent_bytes, (196 * 1024 + 37) as u64);
            assert_eq!(sent_sha, expected_for_srv);

            tokio::time::sleep(Duration::from_millis(50)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("client connect");
        client
            .send_control(&ControlMessage::Ping { ts_us: 777 })
            .await
            .expect("open control stream");

        // Receive audio frame
        match client.recv_media().await.expect("recv audio") {
            ReceivedMedia::Audio { header, payload } => {
                assert_eq!(header.seq, 77);
                assert_eq!(header.pts_us, 123_456_789);
                assert_eq!(header.sample_rate, 48_000);
                assert_eq!(header.channels, 2);
                assert_eq!(header.codec, AudioCodec::Opus);
                assert_eq!(&payload[..], b"FAKE_OPUS_20MS_FRAME");
            }
            other => panic!("expected ReceivedMedia::Audio, got {other:?}"),
        }

        // Accept streamed file and verify disk bytes + SHA-256
        let (xfer_id, received_path, recv_bytes, recv_sha) = client
            .accept_file_stream(&dst_dir)
            .await
            .expect("accept file stream");
        assert_eq!(xfer_id, 9001);
        assert_eq!(recv_bytes, file_bytes.len() as u64);
        assert_eq!(recv_sha, expected_sha256);
        assert!(received_path.starts_with(&dst_dir));
        let disk_bytes = std::fs::read(&received_path).unwrap();
        assert_eq!(disk_bytes, file_bytes);

        client.close();
        server_task.await.unwrap();
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn p2p_secret_key_persists_with_0600_and_validates_relay_url() {
        let temp_dir = std::env::temp_dir().join(format!(
            "vela_p2p_key_test_{}_{}",
            std::process::id(),
            TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let k1 = p2p::load_or_generate_secret_key(Some(&temp_dir)).unwrap();
        let k2 = p2p::load_or_generate_secret_key(Some(&temp_dir)).unwrap();
        assert_eq!(k1.public(), k2.public());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(temp_dir.join("p2p_secret.key"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Ephemeral keys differ
        let e1 = p2p::load_or_generate_secret_key(None).unwrap();
        let e2 = p2p::load_or_generate_secret_key(None).unwrap();
        assert_ne!(e1.public(), e2.public());

        // Relay URL validation
        assert!(p2p::parse_custom_relay_url(None).unwrap().is_none());
        assert!(p2p::parse_custom_relay_url(Some("   ")).unwrap().is_none());
        assert!(
            p2p::parse_custom_relay_url(Some("https://relay.example.com"))
                .unwrap()
                .is_some()
        );
        assert!(
            p2p::parse_custom_relay_url(Some("http://127.0.0.1:3340"))
                .unwrap()
                .is_some()
        );
        assert!(p2p::parse_custom_relay_url(Some("ftp://relay.example.com")).is_err());
        assert!(p2p::parse_custom_relay_url(Some("relay.example.com")).is_err());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn p2p_loopback_fallback_when_direct_candidates_unreachable() {
        use vela_protocol::AudioCodec;

        let server = VelaServer::bind_with_p2p("127.0.0.1:0".parse().unwrap(), None, true, None)
            .await
            .expect("bind server with p2p");
        let p2p_id = server
            .p2p_endpoint_id()
            .expect("p2p endpoint id must be present");
        let server_fp = server.fingerprint_hex();
        assert!(!p2p_id.is_empty());

        // Allocate and immediately drop a UDP socket to get an unreachable loopback port.
        let dead_port = std::net::UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let unreachable_addr: SocketAddr = format!("127.0.0.1:{dead_port}").parse().unwrap();

        let temp_root = std::env::temp_dir().join(format!(
            "vela_p2p_xfer_test_{}_{}",
            std::process::id(),
            TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let src_dir = temp_root.join("src");
        let dst_dir = temp_root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let file_bytes: Vec<u8> = (0..(96 * 1024 + 13)).map(|i| (i % 251) as u8).collect();
        let src_file = src_dir.join("p2p_test.bin");
        std::fs::write(&src_file, &file_bytes).unwrap();
        let expected_sha256 = {
            let mut h = Sha256::new();
            h.update(&file_bytes);
            let digest: [u8; 32] = h.finalize().into();
            format_fingerprint_hex(&digest)
        };

        let src_for_srv = src_file.clone();
        let expected_for_srv = expected_sha256.clone();
        let server_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept p2p session");
            assert!(session.remote_label().starts_with("p2p:"));
            let ping = session.recv_control().await.expect("recv p2p ping");
            assert!(matches!(ping, ControlMessage::Ping { ts_us: 2026 }));
            session
                .send_control(&ControlMessage::Pong {
                    ts_us: 2026,
                    rtt_us: 500,
                    fps: 60,
                    bitrate_kbps: 15_000,
                })
                .await
                .expect("send p2p pong");

            session
                .send_video_frame(
                    VideoFrameHeader {
                        gop_id: 1,
                        frame_id: 1,
                        pts_us: 2000,
                        width: 1280,
                        height: 720,
                        codec: VideoCodec::Hevc,
                        flags: VIDEO_FLAG_KEYFRAME,
                    },
                    Bytes::from_static(b"\x00\x00\x00\x01P2P_IDR"),
                )
                .await
                .expect("send p2p video");

            session
                .send_audio_frame(
                    AudioFrameHeader {
                        seq: 9,
                        pts_us: 99_000,
                        sample_rate: 48_000,
                        channels: 2,
                        codec: AudioCodec::Opus,
                    },
                    Bytes::from_static(b"P2P_OPUS"),
                )
                .await
                .expect("send p2p audio");

            let (sent_bytes, sent_sha) = session
                .send_file_stream(55, &src_for_srv)
                .await
                .expect("send p2p file");
            assert_eq!(sent_bytes, (96 * 1024 + 13) as u64);
            assert_eq!(sent_sha, expected_for_srv);

            tokio::time::sleep(Duration::from_millis(50)).await;
            server.close();
        });

        let (client, label, _fp) = connect_race_with_p2p(
            &[unreachable_addr],
            Some(&server_fp),
            Some(&p2p_id),
            true,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("p2p fallback connect must succeed");
        assert!(
            label.starts_with("p2p:direct:"),
            "expected direct local p2p path label, got {label}"
        );

        client
            .send_control(&ControlMessage::Ping { ts_us: 2026 })
            .await
            .expect("send p2p ping");
        let pong = client.recv_control().await.expect("recv p2p pong");
        assert!(matches!(pong, ControlMessage::Pong { ts_us: 2026, .. }));

        let mut got_video = false;
        let mut got_audio = false;
        for _ in 0..2 {
            match client.recv_media().await.expect("recv p2p media") {
                ReceivedMedia::Video { payload, .. } => {
                    assert_eq!(&payload[..], b"\x00\x00\x00\x01P2P_IDR");
                    got_video = true;
                }
                ReceivedMedia::Audio { payload, .. } => {
                    assert_eq!(&payload[..], b"P2P_OPUS");
                    got_audio = true;
                }
                other => panic!("unexpected media: {other:?}"),
            }
        }
        assert!(got_video && got_audio);

        let (xfer_id, recv_path, recv_bytes, recv_sha) = client
            .accept_file_stream(&dst_dir)
            .await
            .expect("accept p2p file stream");
        assert_eq!(xfer_id, 55);
        assert_eq!(recv_bytes, file_bytes.len() as u64);
        assert_eq!(recv_sha, expected_sha256);
        assert_eq!(std::fs::read(&recv_path).unwrap(), file_bytes);

        client.close();
        server_task.await.unwrap();
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[tokio::test]
    async fn p2p_empty_candidates_dials_immediately() {
        let server = VelaServer::bind_with_p2p("127.0.0.1:0".parse().unwrap(), None, true, None)
            .await
            .expect("bind server with p2p");
        let p2p_id = server.p2p_endpoint_id().unwrap();
        let server_fp = server.fingerprint_hex();

        let srv_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept");
            let ping = session.recv_control().await.unwrap();
            assert!(matches!(ping, ControlMessage::Ping { ts_us: 1 }));
            session
                .send_control(&ControlMessage::Pong {
                    ts_us: 1,
                    rtt_us: 50,
                    fps: 60,
                    bitrate_kbps: 10_000,
                })
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            server.close();
        });

        let (client, label, _) = connect_race_with_p2p(
            &[],
            Some(&server_fp),
            Some(&p2p_id),
            true,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("empty candidates with p2p enabled must connect immediately");
        assert!(label.starts_with("p2p:direct:"));
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        let pong = client.recv_control().await.unwrap();
        assert!(matches!(pong, ControlMessage::Pong { ts_us: 1, .. }));
        client.close();
        srv_task.await.unwrap();
    }

    #[test]
    fn video_reorder_buffer_heals_out_of_order_p_frames_and_new_gop_races() {
        let make_hdr = |gop_id: u32, frame_id: u32, key: bool| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: frame_id as u64 * 16_666,
            width: 2560,
            height: 1600,
            codec: VideoCodec::Hevc,
            flags: if key { VIDEO_FLAG_KEYFRAME } else { 0 },
        };

        let mut buf = VideoReorderBuffer::default();
        // Receive IDR gop=1 frame=1
        let f1 = buf
            .push(make_hdr(1, 1, true), Bytes::from_static(b"idr1"))
            .expect("idr immediate");
        assert_eq!(f1.0.frame_id, 1);

        // Frame 3 arrives slightly before Frame 2 over Wi-Fi: must wait cleanly
        assert!(
            buf.push(make_hdr(1, 3, false), Bytes::from_static(b"p3"))
                .is_none()
        );
        // Frame 2 arrives: delivered immediately, then pop_ready yields Frame 3 in strict order
        let f2 = buf
            .push(make_hdr(1, 2, false), Bytes::from_static(b"p2"))
            .expect("frame 2 immediate");
        assert_eq!(f2.0.frame_id, 2);
        let f3 = buf.pop_ready().expect("frame 3 released in order");
        assert_eq!(f3.0.frame_id, 3);
        assert!(buf.pop_ready().is_none());

        // New GOP race: P-frame (gop=2, frame=11) arrives before IDR (gop=2, frame=10)
        assert!(
            buf.push(make_hdr(2, 11, false), Bytes::from_static(b"g2p11"))
                .is_none()
        );
        let f10 = buf
            .push(make_hdr(2, 10, true), Bytes::from_static(b"g2idr10"))
            .expect("gop 2 idr immediate");
        assert_eq!((f10.0.gop_id, f10.0.frame_id), (2, 10));
        let f11 = buf
            .pop_ready()
            .expect("gop 2 p11 preserved and delivered right after idr");
        assert_eq!((f11.0.gop_id, f11.0.frame_id), (2, 11));

        // Obsolete GOP 1 frame is rejected outright
        assert!(!buf.should_accept_header(&make_hdr(1, 99, false)));

        // Genuine gap exceeding MAX_VIDEO_REORDER_FRAMES drains without deadlocking
        for fid in 13..=(13 + MAX_VIDEO_REORDER_FRAMES as u32) {
            let res = buf.push(make_hdr(2, fid, false), Bytes::from_static(b"gap"));
            if fid < 13 + MAX_VIDEO_REORDER_FRAMES as u32 {
                assert!(res.is_none());
            } else {
                let drained = res.expect("overflow must drain lowest frame");
                assert_eq!(drained.0.frame_id, 13);
            }
        }
    }

    #[tokio::test]
    async fn usb_bridge_provenance_rejects_direct_loopback_udp_and_clears_on_close() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let udp_addr = server.local_addr().unwrap();
        let bridge_port = server
            .usb_bridge_port()
            .expect("ephemeral server must bind USB bridge");
        let fp = server.fingerprint_hex();

        // 1. Direct loopback UDP dialing the QUIC port directly MUST NOT claim USB bridge provenance.
        let srv_direct = Arc::clone(&server);
        let direct_accept = tokio::spawn(async move { srv_direct.accept().await.unwrap() });
        let (direct_client, _, _) = connect_race(&[udp_addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("direct loopback UDP connect");
        direct_client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        let direct_server_sess = direct_accept.await.unwrap();
        assert!(direct_server_sess.remote_address().ip().is_loopback());
        assert!(
            !direct_server_sess.is_via_usb_bridge(),
            "direct loopback UDP must NOT spoof USB bridge provenance"
        );
        drop(direct_client);
        drop(direct_server_sess);

        // 2. Real UsbBridgeServer connection proves provenance while open and clears on drop.
        let srv_usb = Arc::clone(&server);
        let usb_accept = tokio::spawn(async move { srv_usb.accept().await.unwrap() });
        let (usb_client, label, _) = connect_race_with_p2p_and_usb(
            &[],
            Some(&fp),
            None,
            false,
            None,
            Some(bridge_port),
            Duration::from_secs(3),
        )
        .await
        .expect("USB bridge connect");
        assert_eq!(label, "usb:wired");
        usb_client
            .send_control(&ControlMessage::Ping { ts_us: 2 })
            .await
            .unwrap();
        let usb_server_sess = usb_accept.await.unwrap();
        assert!(usb_server_sess.is_via_usb_bridge());
        drop(usb_client);

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while usb_server_sess.is_via_usb_bridge() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(
            !usb_server_sess.is_via_usb_bridge(),
            "USB bridge provenance must clear after bridge client closes"
        );
        server.close();
        assert!(!server.is_accept_loop_alive());
    }

    #[tokio::test]
    async fn usb_bridge_loopback_quic_handshake_control_and_video() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let bridge_port = server
            .usb_bridge_port()
            .expect("ephemeral server must bind USB bridge");
        let fp = server.fingerprint_hex();

        let server_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept usb session");
            assert!(
                session.is_via_usb_bridge(),
                "session accepted via UsbBridgeServer must report verified USB bridge provenance"
            );
            assert!(
                server.is_accept_loop_alive(),
                "accept loop must be alive while serving"
            );
            let ping = session.recv_control().await.expect("recv ping");
            assert!(matches!(ping, ControlMessage::Ping { ts_us: 9090 }));
            session
                .send_control(&ControlMessage::Pong {
                    ts_us: 9090,
                    rtt_us: 300,
                    fps: 120,
                    bitrate_kbps: 45_000,
                })
                .await
                .expect("send pong");
            session
                .send_video_frame(
                    VideoFrameHeader {
                        gop_id: 1,
                        frame_id: 1,
                        pts_us: 8_333,
                        width: 2800,
                        height: 1752,
                        codec: VideoCodec::Hevc,
                        flags: VIDEO_FLAG_KEYFRAME | vela_protocol::VIDEO_FLAG_TEN_BIT,
                    },
                    Bytes::from(vec![0xAB; 16 * 1024]),
                )
                .await
                .expect("send video over usb bridge");
            assert!(matches!(
                session.recv_control().await.unwrap(),
                ControlMessage::Ping { ts_us: 9091 }
            ));
            server.close_gracefully(b"server shutdown").await;
        });

        let (client, label, observed_fp) = connect_race_with_p2p_and_usb(
            &[],
            Some(&fp),
            None,
            false,
            None,
            Some(bridge_port),
            Duration::from_secs(3),
        )
        .await
        .expect("connect over USB bridge");
        assert_eq!(label, "usb:wired");
        assert_eq!(observed_fp, fp);
        assert!(client.is_via_usb_bridge());

        client
            .send_control(&ControlMessage::Ping { ts_us: 9090 })
            .await
            .unwrap();
        let pong = client.recv_control().await.unwrap();
        assert!(matches!(
            pong,
            ControlMessage::Pong {
                ts_us: 9090,
                fps: 120,
                ..
            }
        ));

        match client.recv_media().await.unwrap() {
            ReceivedMedia::Video { header, payload } => {
                assert!(header.is_keyframe());
                assert!(header.is_ten_bit());
                assert_eq!(payload.len(), 16 * 1024);
            }
            other => panic!("expected video over usb bridge, got {other:?}"),
        }

        client
            .send_control(&ControlMessage::Ping { ts_us: 9091 })
            .await
            .unwrap();
        // Read only after the bridge EOF watcher has run, so local cleanup cannot
        // silently replace the peer's previously delivered close reason.
        tokio::time::timeout(Duration::from_secs(1), async {
            server_task.await.unwrap();
            while !client.usb_eof_task.as_ref().unwrap().is_finished() {
                tokio::task::yield_now().await;
            }
            assert!(matches!(
                client.recv_control().await,
                Err(TransportError::PeerShutdown(reason)) if reason == "server shutdown"
            ));
        })
        .await
        .expect("USB bridge should close promptly");
    }

    #[tokio::test]
    async fn concurrent_uni_demux_fast_input_cursor_and_audio_video() {
        use vela_protocol::{AudioCodec, FastInputOp};

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let server_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept session");
            let _ = session.recv_control().await.expect("recv ping");

            // Receive two binary FastInput packets from client on persistent 0x05 stream
            let p1 = session.recv_fast_input().await.expect("fast input 1");
            assert_eq!(p1.op_kind().unwrap(), FastInputOp::PointerMove);
            assert!((p1.f0 - 0.25).abs() < 1e-6);
            assert!((p1.f1 - 0.75).abs() < 1e-6);

            let p2 = session.recv_fast_input().await.expect("fast input 2");
            assert_eq!(p2.op_kind().unwrap(), FastInputOp::Stylus);
            assert_eq!(p2.flags, 0x05);
            assert!((p2.f2 - 0.9).abs() < 1e-6);

            // Send cursor update with PNG + position-only cursor update on persistent 0x06 stream
            session
                .send_cursor_update(
                    CursorUpdateHeader {
                        visible: true,
                        hot_x: 3,
                        hot_y: 5,
                        width: 24,
                        height: 24,
                        x_norm: 0.4,
                        y_norm: 0.6,
                        shape_hash: 0x1122_3344_5566_7788,
                        img_len: 8,
                        in_bounds: true,
                        input_echo_seq: 0,
                    },
                    Bytes::from_static(b"\x89PNGDATA"),
                )
                .await
                .expect("send cursor with image");

            session
                .send_cursor_update(
                    CursorUpdateHeader {
                        visible: true,
                        hot_x: 3,
                        hot_y: 5,
                        width: 24,
                        height: 24,
                        x_norm: 0.45,
                        y_norm: 0.65,
                        shape_hash: 0x1122_3344_5566_7788,
                        img_len: 0,
                        in_bounds: true,
                        input_echo_seq: 0,
                    },
                    Bytes::new(),
                )
                .await
                .expect("send cursor move");

            // Send a large 128KB video IDR concurrently with a 20ms Opus audio frame
            session
                .send_video_frame(
                    VideoFrameHeader {
                        gop_id: 1,
                        frame_id: 1,
                        pts_us: 10_000,
                        width: 2560,
                        height: 1600,
                        codec: VideoCodec::Hevc,
                        flags: VIDEO_FLAG_KEYFRAME,
                    },
                    Bytes::from(vec![0x5A; 128 * 1024]),
                )
                .await
                .expect("send large video");

            session
                .send_audio_frame(
                    AudioFrameHeader {
                        seq: 12,
                        pts_us: 20_000,
                        sample_rate: 48_000,
                        channels: 2,
                        codec: AudioCodec::Opus,
                    },
                    Bytes::from_static(b"OPUS_CONCURRENT"),
                )
                .await
                .expect("send audio");

            tokio::time::sleep(Duration::from_millis(100)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("client connect");
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();

        client
            .send_fast_input(FastInputPacket {
                op: FastInputOp::PointerMove as u8,
                flags: 0,
                aux: 0,
                f0: 0.25,
                f1: 0.75,
                f2: 0.0,
                f3: 0.0,
                f4: 0.0,
            })
            .await
            .unwrap();
        client
            .send_fast_input(FastInputPacket {
                op: FastInputOp::Stylus as u8,
                flags: 0x05,
                aux: 1,
                f0: 0.3,
                f1: 0.4,
                f2: 0.9,
                f3: 10.0,
                f4: -5.0,
            })
            .await
            .unwrap();

        let mut got_png_cursor = false;
        let mut got_pos_cursor = false;
        for _ in 0..2 {
            let (c, png) = client.recv_cursor_update().await.expect("cursor update");
            assert!(c.visible);
            assert_eq!(c.shape_hash, 0x1122_3344_5566_7788);
            if !png.is_empty() {
                assert_eq!(&png[..], b"\x89PNGDATA");
                got_png_cursor = true;
            } else {
                assert_eq!(c.img_len, 0);
                assert!((c.x_norm - 0.45).abs() < 1e-6);
                got_pos_cursor = true;
            }
        }
        assert!(got_png_cursor && got_pos_cursor);

        let mut got_video = false;
        let mut got_audio = false;
        for _ in 0..2 {
            match client.recv_media().await.expect("recv media") {
                ReceivedMedia::Audio { header, payload } => {
                    assert_eq!(header.seq, 12);
                    assert_eq!(&payload[..], b"OPUS_CONCURRENT");
                    got_audio = true;
                }
                ReceivedMedia::Video { payload, .. } => {
                    assert_eq!(payload.len(), 128 * 1024);
                    got_video = true;
                }
                other => panic!("unexpected media: {other:?}"),
            }
        }
        assert!(got_video && got_audio);

        client.close();
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn mutual_auth_rejects_unauthorized_peer_and_enrolls_via_pairing_token() {
        let cert_dir = std::env::temp_dir().join(format!(
            "vela_mtls_auth_test_{}_{}",
            std::process::id(),
            TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&cert_dir);

        let server =
            Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), Some(&cert_dir)).unwrap());
        assert!(
            server.is_auth_enforced(),
            "persistent host with cert_dir MUST enforce mutual auth by default"
        );
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let initial_token = server.pairing_token();

        let client_a_id = ClientIdentity::generate_ephemeral().unwrap();
        let client_b_id = ClientIdentity::generate_ephemeral().unwrap();

        let active_peer = Arc::new(std::sync::Mutex::new(Option::<String>::None));
        let rejected_count = Arc::new(AtomicUsize::new(0));
        let srv = server.clone();
        let active_peer_srv = active_peer.clone();
        let rejected_srv = rejected_count.clone();
        let srv_task = tokio::spawn(async move {
            while let Some(inc) = srv.accept_incoming().await {
                let active_peer = active_peer_srv.clone();
                let rejected = rejected_srv.clone();
                tokio::spawn(async move {
                    let session = match inc.accept().await {
                        Ok(s) => s,
                        Err(_) => {
                            rejected.fetch_add(1, Ordering::SeqCst);
                            return;
                        }
                    };
                    *active_peer.lock().unwrap_or_else(|e| e.into_inner()) =
                        session.peer_auth_id().map(str::to_string);
                    while let Ok(msg) = session.recv_control().await {
                        match msg {
                            ControlMessage::Hello { .. } => {
                                let _ = session
                                    .send_control(&ControlMessage::HelloAck {
                                        protocol_version: PROTOCOL_VERSION,
                                        host_name: "AuthMac".into(),
                                        display_width: 1280,
                                        display_height: 720,
                                        scale: 2,
                                        orientation: Orientation::Landscape,
                                        active_codec: VideoCodec::Hevc,
                                    })
                                    .await;
                            }
                            ControlMessage::Ping { ts_us } => {
                                let _ = session
                                    .send_control(&ControlMessage::Pong {
                                        ts_us,
                                        rtt_us: 100,
                                        fps: 60,
                                        bitrate_kbps: 20_000,
                                    })
                                    .await;
                            }
                            ControlMessage::Disconnect => break,
                            _ => {}
                        }
                    }
                });
            }
        });

        // 1. Unauthorized client B with wrong token is rejected
        let (bad_b, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &client_b_id, Duration::from_secs(2))
                .await
                .unwrap();
        bad_b
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Intruder".into(),
                width: 1000,
                height: 1000,
                scale: 2,
                orientation: Orientation::Portrait,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: Some("wrong-token".into()),
                client_id: None,
            })
            .await
            .unwrap();
        let err = tokio::time::timeout(Duration::from_secs(2), bad_b.recv_control())
            .await
            .unwrap()
            .expect_err("unauthorized client MUST be closed by host");
        assert!(
            matches!(err, TransportError::Unauthorized(_))
                && err.to_string().contains("401")
                && err.to_string().contains("unauthorized"),
            "unauthorized peer must receive explicit 401 reason, got: {err}"
        );

        // 2. Client A pairs with valid pairing_token -> enrolled and Hello replayed cleanly
        let (good_a, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &client_a_id, Duration::from_secs(2))
                .await
                .unwrap();
        good_a
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "AuthorizedPhone".into(),
                width: 1260,
                height: 2800,
                scale: 2,
                orientation: Orientation::Portrait,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: Some(initial_token.clone()),
                client_id: Some("phone-a".into()),
            })
            .await
            .unwrap();
        let ack = tokio::time::timeout(Duration::from_secs(2), good_a.recv_control())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(ack, ControlMessage::HelloAck { .. }));

        let expected_a_peer = format!("tls:{}", client_a_id.fingerprint_hex());
        assert_eq!(
            active_peer
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref(),
            Some(expected_a_peer.as_str())
        );
        // Single-use pairing token must auto-rotate immediately upon first peer enrollment!
        let auto_rotated_token = server.pairing_token();
        assert_ne!(
            auto_rotated_token, initial_token,
            "pairing token must auto-rotate immediately after enrolling a new device"
        );
        assert_eq!(server.authorized_peer_count(), 1);

        // 3. Unauthorized client B tries to connect while A is active -> rejected & CANNOT displace A
        let (bad_b2, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &client_b_id, Duration::from_secs(2))
                .await
                .unwrap();
        bad_b2
            .send_control(&ControlMessage::Ping { ts_us: 999 })
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(2), bad_b2.recv_control())
                .await
                .unwrap()
                .is_err()
        );
        // Client A's active session is completely undisturbed!
        good_a
            .send_control(&ControlMessage::Ping { ts_us: 77 })
            .await
            .unwrap();
        let pong_a = tokio::time::timeout(Duration::from_secs(2), good_a.recv_control())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(pong_a, ControlMessage::Pong { ts_us: 77, .. }));
        assert_eq!(
            active_peer
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref(),
            Some(expected_a_peer.as_str())
        );
        good_a.close();

        // 4. Rotate pairing token: old token no longer enrolls B, while enrolled A reconnects WITHOUT token!
        let new_token = server.rotate_pairing_token().unwrap();
        assert_ne!(new_token, initial_token);

        let (bad_b3, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &client_b_id, Duration::from_secs(2))
                .await
                .unwrap();
        bad_b3
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "StaleToken".into(),
                width: 1000,
                height: 1000,
                scale: 2,
                orientation: Orientation::Portrait,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: Some(initial_token),
                client_id: None,
            })
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(2), bad_b3.recv_control())
                .await
                .unwrap()
                .is_err()
        );

        let (reconn_a, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &client_a_id, Duration::from_secs(2))
                .await
                .unwrap();
        reconn_a
            .send_control(&ControlMessage::Ping { ts_us: 88 })
            .await
            .unwrap();
        let pong_reconn = tokio::time::timeout(Duration::from_secs(2), reconn_a.recv_control())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            pong_reconn,
            ControlMessage::Pong { ts_us: 88, .. }
        ));
        reconn_a.close();

        // 5. Emergency revoke-all removes enrolled client A and rotates pairing token again
        let (revoked_count, post_revoke_token) =
            server.revoke_all_authorized_peers_and_rotate().unwrap();
        assert_eq!(revoked_count, 1);
        assert_eq!(server.authorized_peer_count(), 0);
        assert_ne!(post_revoke_token, new_token);

        let (revoked_a, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &client_a_id, Duration::from_secs(2))
                .await
                .unwrap();
        revoked_a
            .send_control(&ControlMessage::Ping { ts_us: 99 })
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(2), revoked_a.recv_control())
                .await
                .unwrap()
                .is_err(),
            "revoked peer MUST be rejected on reconnect"
        );

        assert!(rejected_count.load(Ordering::SeqCst) >= 4);
        server.close();
        srv_task.abort();
        let _ = std::fs::remove_dir_all(&cert_dir);
    }

    #[tokio::test]
    async fn p2p_verifies_remote_identity_instead_of_echoing_unverified_passthrough() {
        let server = VelaServer::bind_with_p2p("127.0.0.1:0".parse().unwrap(), None, true, None)
            .await
            .expect("bind server with p2p");
        let p2p_id = server.p2p_endpoint_id().unwrap();
        let decoy_fp = "11".repeat(32);

        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.expect("accept p2p");
            let ping = sess.recv_control().await.unwrap();
            assert!(matches!(ping, ControlMessage::Ping { ts_us: 1 }));
            sess.send_control(&ControlMessage::Pong {
                ts_us: 1,
                rtt_us: 50,
                fps: 60,
                bitrate_kbps: 10_000,
            })
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            server.close();
        });

        let (client, _label, verified_id) = connect_race_with_p2p(
            &[],
            Some(&decoy_fp),
            Some(&p2p_id),
            true,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("p2p connect");
        assert_ne!(
            verified_id, decoy_fp,
            "P2P MUST NEVER echo unverified pinned_passthrough"
        );
        assert_eq!(verified_id, format!("p2p:{p2p_id}"));
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        let pong = client.recv_control().await.unwrap();
        assert!(matches!(pong, ControlMessage::Pong { ts_us: 1, .. }));
        client.close();
        srv_task.await.unwrap();
    }

    #[test]
    fn parse_pinned_tls_self_heals_legacy_67_char_p2p_fingerprint() {
        let hex64 = "a".repeat(64);
        // Valid 64-hex TLS fingerprint stays pinned.
        let (pin, rec) = parse_pinned_tls_or_legacy_p2p(Some(&hex64)).unwrap();
        assert_eq!(pin, Some([0xAA; 32]));
        assert_eq!(rec, None);

        // Legacy 68-char "p2p:<64-hex>" & colon-stripped 67-char "p2p<64-hex>" (Issue #19)
        // must NEVER fail TLS pinning and must recover the 64-hex P2P EndpointId.
        let legacy68 = format!("p2p:{hex64}");
        let legacy67 = format!("p2p{hex64}");
        assert_eq!(legacy67.len(), 67);
        assert_eq!(
            parse_pinned_tls_or_legacy_p2p(Some(&legacy68)).unwrap(),
            (None, Some(hex64.clone()))
        );
        assert_eq!(
            parse_pinned_tls_or_legacy_p2p(Some(&legacy67)).unwrap(),
            (None, Some(hex64))
        );

        // Truly malformed non-p2p fingerprints must still be rejected.
        assert!(parse_pinned_tls_or_legacy_p2p(Some("not-a-valid-fp")).is_err());
    }

    async fn connect_p2p_with_client_identity(
        endpoint_id: &str,
        identity: &ClientIdentity,
    ) -> Result<VelaSession, TransportError> {
        let seed = identity
            .ed25519_secret_seed()
            .expect("ClientIdentity must expose Ed25519 seed");
        let secret = iroh::SecretKey::from_bytes(&seed);
        let (ep, conn, _label) =
            p2p::dial_p2p_with_key(endpoint_id, None, secret, Duration::from_secs(5)).await?;
        let verified_peer_id = format!("p2p:{}", conn.remote_id());
        let qconn = QuicConn::P2p {
            conn,
            owned_endpoint: Some(Arc::new(OwnedP2pEndpoint::new(ep))),
        };
        let (ctrl_send, ctrl_recv) = qconn.open_bi().await?;
        Ok(VelaSession::new(
            qconn,
            ctrl_send,
            ctrl_recv,
            None,
            Some(verified_peer_id),
            Arc::new(AtomicU64::new(0)),
        ))
    }

    #[test]
    fn unified_ed25519_client_key_matches_tls_cert_and_iroh_endpoint_id() {
        let id = ClientIdentity::generate_ephemeral().expect("ephemeral client identity");
        let seed = id
            .ed25519_secret_seed()
            .expect("extract Ed25519 seed from PKCS#8 DER");
        let cert_pk = id
            .ed25519_pubkey()
            .expect("extract Ed25519 pubkey from X.509 DER");
        let iroh_secret = iroh::SecretKey::from_bytes(&seed);
        assert_eq!(
            iroh_secret.public().as_bytes(),
            &cert_pk,
            "iroh SecretKey derived from client_key.der MUST match SPKI Ed25519 pubkey in client_cert.der"
        );
        assert_eq!(
            iroh_secret.public().to_string(),
            format_fingerprint_hex(&cert_pk),
            "iroh EndpointId string MUST equal lowercase 64-hex Ed25519 pubkey"
        );
    }

    fn make_test_hello(
        client_id: &str,
        client_name: &str,
        pairing_token: Option<String>,
    ) -> ControlMessage {
        ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: client_name.to_string(),
            width: 1920,
            height: 1080,
            scale: 2,
            orientation: Orientation::Landscape,
            prefer_codec: VideoCodec::Hevc,
            pairing_token,
            client_id: Some(client_id.to_string()),
        }
    }

    fn make_test_hello_ack() -> ControlMessage {
        ControlMessage::HelloAck {
            protocol_version: PROTOCOL_VERSION,
            host_name: "TestWin".into(),
            display_width: 1920,
            display_height: 1080,
            scale: 1,
            orientation: Orientation::Landscape,
            active_codec: VideoCodec::Hevc,
        }
    }

    #[tokio::test]
    async fn lan_paired_client_roams_to_p2p_without_repairing_and_revocation_blocks_both() {
        let cert_dir = std::env::temp_dir().join(format!(
            "vela_dual_transport_lan_to_p2p_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&cert_dir);

        let server = Arc::new(
            VelaServer::bind_with_p2p("127.0.0.1:0".parse().unwrap(), Some(&cert_dir), true, None)
                .await
                .expect("bind enforced server with p2p"),
        );
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let p2p_id = server.p2p_endpoint_id().unwrap();
        let initial_token = server.pairing_token();
        let client_id = ClientIdentity::generate_ephemeral().unwrap();

        let srv_ref = Arc::clone(&server);
        let srv_task = tokio::spawn(async move {
            while let Some(sess) = srv_ref.accept().await {
                if let Ok(ControlMessage::Hello { .. }) = sess.recv_control().await {
                    let _ = sess.send_control(&make_test_hello_ack()).await;
                    let _ =
                        tokio::time::timeout(Duration::from_millis(200), sess.recv_control()).await;
                }
            }
        });

        // 1) Initial pairing over LAN Direct QUIC with single-use pairing_token
        let (lan_sess, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &client_id, Duration::from_secs(3))
                .await
                .expect("initial LAN connect");
        lan_sess
            .send_control(&make_test_hello(
                "mac-test-1",
                "MacBook Pro",
                Some(initial_token.clone()),
            ))
            .await
            .unwrap();
        let ack1 = tokio::time::timeout(Duration::from_secs(3), lan_sess.recv_control())
            .await
            .unwrap()
            .expect("LAN pairing HelloAck");
        assert!(matches!(ack1, ControlMessage::HelloAck { .. }));
        lan_sess.close();

        // Single-use pairing_token MUST have rotated immediately, and peer count MUST be 1
        assert_ne!(server.pairing_token(), initial_token);
        assert_eq!(server.authorized_peer_count(), 1);

        // 2) Same client roams to iroh P2P WITHOUT fresh pairing_token (sending stale expired
        //    token proves authorization came from the unified Ed25519 key): MUST succeed!
        let p2p_sess = connect_p2p_with_client_identity(&p2p_id, &client_id)
            .await
            .expect("P2P roam connect");
        p2p_sess
            .send_control(&make_test_hello(
                "mac-test-1",
                "MacBook Pro",
                Some(initial_token.clone()),
            ))
            .await
            .unwrap();
        let ack2 = tokio::time::timeout(Duration::from_secs(3), p2p_sess.recv_control())
            .await
            .unwrap()
            .expect("P2P roam after LAN pairing MUST succeed without re-pairing");
        assert!(matches!(ack2, ControlMessage::HelloAck { .. }));
        assert_eq!(server.authorized_peer_count(), 1);
        p2p_sess.close();

        // 3) Revoking the single device record MUST atomically block BOTH LAN and P2P!
        let enrolled_peer_id = server.authorized_peers()[0].peer_id.clone();
        assert!(server.revoke_authorized_peer(&enrolled_peer_id).unwrap());
        assert_eq!(server.authorized_peer_count(), 0);

        let (revoked_lan, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &client_id, Duration::from_secs(3))
                .await
                .unwrap();
        revoked_lan
            .send_control(&make_test_hello("mac-test-1", "MacBook Pro", None))
            .await
            .unwrap();
        let lan_err = tokio::time::timeout(Duration::from_secs(3), revoked_lan.recv_control())
            .await
            .unwrap()
            .expect_err("revoked peer MUST be rejected on LAN");
        assert!(matches!(lan_err, TransportError::Unauthorized(_)));
        revoked_lan.close();

        let revoked_p2p = connect_p2p_with_client_identity(&p2p_id, &client_id)
            .await
            .unwrap();
        revoked_p2p
            .send_control(&make_test_hello("mac-test-1", "MacBook Pro", None))
            .await
            .unwrap();
        let p2p_err = tokio::time::timeout(Duration::from_secs(3), revoked_p2p.recv_control())
            .await
            .unwrap()
            .expect_err("revoked peer MUST be rejected on P2P");
        assert!(matches!(p2p_err, TransportError::Unauthorized(_)));
        revoked_p2p.close();

        server.close();
        srv_task.abort();
        let _ = std::fs::remove_dir_all(&cert_dir);
    }

    #[tokio::test]
    async fn p2p_paired_client_roams_to_lan_and_legacy_tls_record_backfills_p2p() {
        let cert_dir = std::env::temp_dir().join(format!(
            "vela_dual_transport_p2p_to_lan_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&cert_dir);

        // Pre-seed a legacy v0.6.2 `tls:<fp>`-only record (NO `ed25519_pubkey` field) on disk
        let legacy_client = ClientIdentity::generate_ephemeral().unwrap();
        let legacy_peer_id = format!("tls:{}", legacy_client.fingerprint_hex());
        {
            let mut store = AuthorizedClientsStore::load_or_create(&cert_dir).unwrap();
            store
                .enroll(
                    legacy_peer_id.clone(),
                    Some("legacy-phone".into()),
                    Some("Legacy Phone".into()),
                )
                .unwrap();
        }

        let server = Arc::new(
            VelaServer::bind_with_p2p("127.0.0.1:0".parse().unwrap(), Some(&cert_dir), true, None)
                .await
                .expect("bind server"),
        );
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let p2p_id = server.p2p_endpoint_id().unwrap();
        let pairing_token = server.pairing_token();

        let srv_ref = Arc::clone(&server);
        let srv_task = tokio::spawn(async move {
            while let Some(sess) = srv_ref.accept().await {
                if let Ok(ControlMessage::Hello { .. }) = sess.recv_control().await {
                    let _ = sess.send_control(&make_test_hello_ack()).await;
                    let _ =
                        tokio::time::timeout(Duration::from_millis(200), sess.recv_control()).await;
                }
            }
        });

        // A) P2P-first pairing -> LAN Direct roam without pairing_token
        let p2p_first_client = ClientIdentity::generate_ephemeral().unwrap();
        let s1 = connect_p2p_with_client_identity(&p2p_id, &p2p_first_client)
            .await
            .unwrap();
        s1.send_control(&make_test_hello("p2p-first", "Tablet", Some(pairing_token)))
            .await
            .unwrap();
        let ack = tokio::time::timeout(Duration::from_secs(3), s1.recv_control())
            .await
            .unwrap()
            .expect("P2P initial pairing ack");
        assert!(matches!(ack, ControlMessage::HelloAck { .. }));
        s1.close();

        let (s2, _, _) = connect_direct_with_identity(
            addr,
            Some(&fp),
            &p2p_first_client,
            Duration::from_secs(3),
        )
        .await
        .unwrap();
        s2.send_control(&make_test_hello("p2p-first", "Tablet", None))
            .await
            .unwrap();
        let ack_lan = tokio::time::timeout(Duration::from_secs(3), s2.recv_control())
            .await
            .unwrap()
            .expect("LAN roam after P2P pairing MUST succeed without re-pairing");
        assert!(matches!(ack_lan, ControlMessage::HelloAck { .. }));
        s2.close();

        // B) Legacy v0.6.2 `tls:`-only client connects once over LAN -> auto-backfills ed25519_pubkey
        //    -> immediately succeeds over P2P without re-pairing!
        let (leg_lan, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &legacy_client, Duration::from_secs(3))
                .await
                .unwrap();
        leg_lan
            .send_control(&make_test_hello("legacy-phone", "Legacy Phone", None))
            .await
            .unwrap();
        let leg_ack1 = tokio::time::timeout(Duration::from_secs(3), leg_lan.recv_control())
            .await
            .unwrap()
            .expect("legacy LAN connect ack");
        assert!(matches!(leg_ack1, ControlMessage::HelloAck { .. }));
        leg_lan.close();

        // Verify disk store persisted the backfilled ed25519_pubkey
        let reloaded = AuthorizedClientsStore::load_or_create(&cert_dir).unwrap();
        let leg_rec = reloaded
            .list()
            .into_iter()
            .find(|r| r.peer_id == legacy_peer_id)
            .expect("legacy record present");
        assert_eq!(
            leg_rec.ed25519_pubkey.as_deref(),
            Some(format_fingerprint_hex(&legacy_client.ed25519_pubkey().unwrap()).as_str())
        );

        // Now legacy client roams to P2P without pairing_token -> succeeds!
        let leg_p2p = connect_p2p_with_client_identity(&p2p_id, &legacy_client)
            .await
            .unwrap();
        leg_p2p
            .send_control(&make_test_hello("legacy-phone", "Legacy Phone", None))
            .await
            .unwrap();
        let leg_ack2 = tokio::time::timeout(Duration::from_secs(3), leg_p2p.recv_control())
            .await
            .unwrap()
            .expect("legacy client P2P roam after LAN backfill MUST succeed");
        assert!(matches!(leg_ack2, ControlMessage::HelloAck { .. }));
        leg_p2p.close();

        server.close();
        srv_task.abort();
        let _ = std::fs::remove_dir_all(&cert_dir);
    }

    #[tokio::test]
    async fn recv_media_bounds_unclaimed_disposable_resets_without_skipping_references() {
        use vela_protocol::VIDEO_FLAG_DISPOSABLE;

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

            // Send the odd frame's header first, then reset it only after its preceding
            // reference has crossed the real QUIC demux. Drain once like Android.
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
            // Other viewers never drain the decoder hints. Only the most recent
            // 128 actual resets may remain, in arrival order.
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

    #[test]
    fn video_reorder_buffer_skips_disposable_in_0ms_and_times_out_within_dynamic_window() {
        let make = |gop_id: u32, frame_id: u32, flags: u8| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: frame_id as u64 * 8_333,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags,
        };

        let t0 = Instant::now();
        let mut buf = VideoReorderBuffer::default();
        assert_eq!(
            buf.push_at(
                t0,
                make(1, 1, VIDEO_FLAG_KEYFRAME),
                Bytes::from_static(b"idr")
            )
            .unwrap()
            .0
            .frame_id,
            1
        );

        // Frame 3 arrives while disposable frame 2 is missing -> buffers briefly
        assert!(
            buf.push_at(t0, make(1, 3, 0), Bytes::from_static(b"p3"))
                .is_none()
        );
        // Sender resets disposable frame 2 -> 0ms skip immediately releases frame 3!
        buf.mark_disposable_dropped(1, 2);
        let f3 = buf
            .pop_ready()
            .expect("disposable skip must release frame 3 immediately with 0ms stall");
        assert_eq!(f3.0.frame_id, 3);
        assert!(buf.next_gap_deadline().is_none());

        // Now frame 5 arrives while frame 4 is missing (no reset signal):
        assert!(
            buf.push_at(t0, make(1, 5, 0), Bytes::from_static(b"p5"))
                .is_none()
        );
        assert!(buf.pop_timed_out(t0 + Duration::from_millis(5)).is_none());
        let f5 = buf
            .pop_timed_out(t0 + VIDEO_REORDER_TIMEOUT)
            .expect("80ms min reorder timeout must release frame 5 without waiting 16 frames");
        assert_eq!(f5.0.frame_id, 5);
    }

    #[test]
    fn datagram_sequence_filter_rejects_stale_and_handles_wraparound() {
        assert!(is_newer_dgram_seq(1, None));
        assert!(is_newer_dgram_seq(2, Some(1)));
        assert!(!is_newer_dgram_seq(1, Some(1)));
        assert!(!is_newer_dgram_seq(1, Some(2)));
        assert!(is_newer_dgram_seq(0, Some(u32::MAX)));
        assert!(!is_newer_dgram_seq(u32::MAX, Some(0)));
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
            // Refuse only the response stream. The full file still arrives and is flushed.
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

        // Hold back the last byte until the first one has reached the staging file.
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

    #[tokio::test]
    async fn accept_file_stream_enforces_512mib_cap_and_offer_authorizer() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let temp_root = std::env::temp_dir().join(format!(
            "vela_file_auth_test_{}_{}",
            std::process::id(),
            TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let dst_dir = temp_root.join("dst");
        let src_file = temp_root.join("small.bin");
        std::fs::create_dir_all(&dst_dir).unwrap();
        std::fs::write(&src_file, b"secret-file-body").unwrap();

        let dst_srv = dst_dir.clone();
        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.expect("accept");
            let _ = sess.recv_control().await.unwrap();
            // Only authorize transfer_id == 42
            sess.set_file_transfer_authorizer(|xfer_id, _size| xfer_id == 42);

            // 1. Unauthorized transfer_id 99 must be rejected BEFORE creating any file on disk
            let err1 = sess
                .accept_file_stream(&dst_srv)
                .await
                .expect_err("unauthorized file stream must fail");
            assert!(err1.to_string().contains("not authorized"), "got {err1}");

            // 2. Oversized declared file (> 512 MiB) must be rejected BEFORE creating any file
            let err2 = sess
                .accept_file_stream(&dst_srv)
                .await
                .expect_err("oversized file stream must fail");
            assert!(err2.to_string().contains("exceeds maximum"), "got {err2}");

            tokio::time::sleep(Duration::from_millis(30)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();

        // Attempt 1: unauthorized transfer_id = 99
        assert!(client.send_file_stream(99, &src_file).await.is_err());

        // Attempt 2: manually send header claiming MAX_INCOMING_FILE_BYTES + 1 with authorized id 42
        let (mut send, mut recv) = client.conn.open_bi().await.unwrap();
        let mut head = BytesMut::new();
        FileStreamHeader {
            transfer_id: 42,
            size_bytes: MAX_INCOMING_FILE_BYTES + 1,
        }
        .encode(&mut head);
        send.write_all(&head).await.unwrap();
        send.finish();
        let mut ack = [0u8; 1];
        recv.read_exact(&mut ack).await.unwrap();
        assert_eq!(ack[0], 0x00);

        srv_task.await.unwrap();
        // Verify ZERO temp files were created in dst_dir!
        assert_eq!(std::fs::read_dir(&dst_dir).unwrap().count(), 0);
        client.close();
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[tokio::test]
    async fn usb_bridge_eof_closes_quic_session_immediately_and_rebind_works() {
        // 1. USB bridge EOF immediately terminates QUIC session (no 20s idle timeout hang!)
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let bridge_port = server.usb_bridge_port().unwrap();
        let fp = server.fingerprint_hex();

        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.unwrap();
            let _ = sess.recv_control().await.unwrap();
            let _ = ready_tx.send(());
            tokio::time::sleep(Duration::from_millis(20)).await;
            // Drop ONLY the USB bridge (simulating cable unplug without QUIC CONNECTION_CLOSE)
            if let Some(b) = &server.usb_bridge {
                b.close();
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            server.close();
        });

        let (client, label, _) = connect_race_with_p2p_and_usb(
            &[],
            Some(&fp),
            None,
            false,
            None,
            Some(bridge_port),
            Duration::from_secs(3),
        )
        .await
        .unwrap();
        assert_eq!(label, "usb:wired");
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        ready_rx.await.unwrap();

        let closed_err = tokio::time::timeout(Duration::from_millis(800), client.recv_control())
            .await
            .expect("USB TCP EOF MUST close QUIC session within <800ms (no 20s hang!)");
        assert!(closed_err.is_err());
        srv_task.await.unwrap();

        // 2. Client dual-stack socket rebind keeps direct QUIC session alive across network changes
        let server2 = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr2 = server2.local_addr().unwrap();
        let fp2 = server2.fingerprint_hex();
        let srv2_task = tokio::spawn(async move {
            let sess = server2.accept().await.unwrap();
            for _ in 0..2 {
                if let Ok(ControlMessage::Ping { ts_us }) = sess.recv_control().await {
                    let _ = sess
                        .send_control(&ControlMessage::Pong {
                            ts_us,
                            rtt_us: 100,
                            fps: 60,
                            bitrate_kbps: 20_000,
                        })
                        .await;
                }
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
            server2.close();
        });

        let (c2, _, _) = connect_race(&[addr2], Some(&fp2), Duration::from_secs(3))
            .await
            .unwrap();
        c2.send_control(&ControlMessage::Ping { ts_us: 10 })
            .await
            .unwrap();
        assert!(matches!(
            c2.recv_control().await.unwrap(),
            ControlMessage::Pong { ts_us: 10, .. }
        ));
        c2.rebind_network().await.expect("rebind_network");
        c2.send_control(&ControlMessage::Ping { ts_us: 20 })
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), c2.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::Pong { ts_us: 20, .. }
        ));
        c2.close();
        srv2_task.await.unwrap();
    }

    #[tokio::test]
    async fn binary_asset_0x07_and_client_virtual_mic_0x08_roundtrip_over_quic() {
        use vela_protocol::{AssetKind, AudioCodec};

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.unwrap();
            let msg = sess.recv_control().await.unwrap();
            assert_eq!(msg, ControlMessage::AudioMicControl { mic_enabled: true });

            // Receive Client -> Host virtual mic audio frame (0x08)
            let (mic_hdr, mic_bytes) =
                tokio::time::timeout(Duration::from_secs(2), sess.recv_client_audio_frame())
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(mic_hdr.seq, 7);
            assert_eq!(mic_hdr.sample_rate, 48_000);
            assert_eq!(mic_hdr.channels, 1);
            assert_eq!(mic_hdr.codec, AudioCodec::Opus);
            assert_eq!(&mic_bytes[..], b"opus-client-mic-frame");

            // Send Host -> Client low-priority binary assets (0x07)
            sess.send_binary_asset(
                AssetFrameHeader {
                    asset_kind: AssetKind::AppIcon,
                    asset_id: 1001,
                    flags: 1,
                    payload_len: 0,
                },
                Bytes::from_static(b"\x89PNG-app-icon-payload"),
            )
            .await
            .unwrap();

            // Receive Client -> Host clipboard image binary asset (0x07)
            let (clip_hdr, clip_bytes) =
                tokio::time::timeout(Duration::from_secs(2), sess.recv_binary_asset())
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(clip_hdr.asset_kind, AssetKind::ClipboardImage);
            assert_eq!(clip_hdr.asset_id, 2002);
            assert_eq!(clip_hdr.flags, 2);
            assert_eq!(clip_hdr.payload_len as usize, clip_bytes.len());
            assert_eq!(&clip_bytes[..], b"webp-clipboard-image-bytes");

            // Oversized binary asset (> MAX_BINARY_ASSET_BYTES) must be rejected on send
            let oversized = Bytes::from(vec![0u8; MAX_BINARY_ASSET_BYTES + 1]);
            assert!(
                sess.send_binary_asset(
                    AssetFrameHeader {
                        asset_kind: AssetKind::WindowThumbnail,
                        asset_id: 9999,
                        flags: 0,
                        payload_len: 0,
                    },
                    oversized,
                )
                .await
                .is_err()
            );

            sess.send_control(&ControlMessage::Pong {
                ts_us: 88,
                rtt_us: 100,
                fps: 120,
                bitrate_kbps: 30_000,
            })
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::AudioMicControl { mic_enabled: true })
            .await
            .unwrap();

        client
            .send_client_audio_frame(
                AudioFrameHeader {
                    seq: 7,
                    pts_us: 42_000,
                    sample_rate: 48_000,
                    channels: 1,
                    codec: AudioCodec::Opus,
                },
                Bytes::from_static(b"opus-client-mic-frame"),
            )
            .await
            .unwrap();

        let (icon_hdr, icon_bytes) =
            tokio::time::timeout(Duration::from_secs(2), client.recv_binary_asset())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(icon_hdr.asset_kind, AssetKind::AppIcon);
        assert_eq!(icon_hdr.asset_id, 1001);
        assert_eq!(&icon_bytes[..], b"\x89PNG-app-icon-payload");

        client
            .send_binary_asset(
                AssetFrameHeader {
                    asset_kind: AssetKind::ClipboardImage,
                    asset_id: 2002,
                    flags: 2,
                    payload_len: 0,
                },
                Bytes::from_static(b"webp-clipboard-image-bytes"),
            )
            .await
            .unwrap();

        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::Pong { ts_us: 88, .. }
        ));
        client.close();
        srv_task.await.unwrap();
    }

    #[test]
    fn chaos_packet_loss_jitter_rtt_shift_abr2_and_reorder_recovery() {
        use vela_protocol::VIDEO_FLAG_DISPOSABLE;

        // Part 1: Multi-phase deterministic network chaos simulation for ABR 2.0
        // Phases:
        //   0..12:  Clean 3ms LAN -> fast ramp to 50 Mbps / 120 fps
        //  12..24:  Roaming onto 52ms 5G with +/-6ms jitter + 4% packet-loss burst -> safe step-down
        //  24..120: Stabilized 50ms 5G with +/-3ms jitter, 0% loss -> 20s sliding window re-anchors & recovers
        // 120..145: Return to 4ms Wi-Fi -> rapid re-acceleration back to 120 fps
        let mut abr = AbrController::with_caps(20_000, 50_000, 120);
        let mut now = Instant::now();
        let mut state: u64 = 0xCAFE_BABE_1234_5678;
        let mut next_u64 = || {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            state.wrapping_mul(0x2545_F491_4F6C_DD1D)
        };

        let mut lan_peak = 0u32;
        for _ in 0..12 {
            now += Duration::from_millis(250);
            let act = abr.on_network_sample_at(
                now,
                TransportStatsSample {
                    rtt: Duration::from_millis(3),
                    sent_packets_delta: 200,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    ..Default::default()
                },
                false,
            );
            lan_peak = lan_peak.max(act.target_bitrate_kbps);
        }
        assert_eq!(lan_peak, 50_000, "clean LAN startup must hit 50 Mbps");

        let mut chaos_min = u32::MAX;
        for _ in 0..12 {
            now += Duration::from_millis(250);
            let jitter_ms = next_u64() % 12;
            let act = abr.on_network_sample_at(
                now,
                TransportStatsSample {
                    rtt: Duration::from_millis(48 + jitter_ms),
                    sent_packets_delta: 150,
                    lost_packets_delta: 6, // 4% packet loss
                    congestion_events_delta: 2,
                    ..Default::default()
                },
                false,
            );
            assert!(
                act.target_bitrate_kbps >= abr::ABR_MIN_KBPS
                    && act.target_bitrate_kbps <= abr::ABR_HARD_MAX_KBPS
            );
            chaos_min = chaos_min.min(act.target_bitrate_kbps);
        }
        assert!(
            chaos_min < 15_000,
            "4% loss + 50ms jump must throttle aggressively: got min {chaos_min}"
        );

        let mut five_g_recovered = AbrAction {
            target_bitrate_kbps: 0,
            target_fps: 30,
        };
        for _ in 0..110 {
            now += Duration::from_millis(250);
            let jitter_ms = next_u64() % 4;
            five_g_recovered = abr.on_network_sample_at(
                now,
                TransportStatsSample {
                    rtt: Duration::from_millis(49 + jitter_ms),
                    sent_packets_delta: 180,
                    lost_packets_delta: 0,
                    congestion_events_delta: 0,
                    ..Default::default()
                },
                false,
            );
        }
        assert!(
            abr.baseline_rtt_ms() >= 48.0 && abr.baseline_rtt_ms() <= 54.0,
            "sliding-window baseline must re-anchor to ~50ms on 5G, got {}",
            abr.baseline_rtt_ms()
        );
        assert!(
            five_g_recovered.target_bitrate_kbps >= 18_000,
            "ABR 2.0 must recover cleanly on jittery zero-loss 5G: got {:?}",
            five_g_recovered
        );
        assert_eq!(
            five_g_recovered.target_fps, 120,
            "clean 50ms 5G path must restore 120fps once queuing inflation settles"
        );

        // Part 2: Deterministic 300-frame chaos schedule through VideoReorderBuffer:
        // out-of-order arrivals, disposable resets (0ms skip), reference losses (80–200ms timeout),
        // and GOP IDR fences (obsolete GOP frames dropped cleanly).
        let mut reorder = VideoReorderBuffer::default();
        let mut sim_t = Instant::now();
        let mut delivered: Vec<(u32, u32, bool)> = Vec::new();
        let mut last_gop = 0u32;
        let mut last_fid = 0u32;

        let mk = |gop_id: u32, frame_id: u32, flags: u8| {
            (
                VideoFrameHeader {
                    gop_id,
                    frame_id,
                    pts_us: (gop_id as u64) * 1_000_000 + (frame_id as u64) * 8_333,
                    width: 1920,
                    height: 1080,
                    codec: VideoCodec::Hevc,
                    flags,
                },
                Bytes::from_static(b"chaos-frame"),
            )
        };

        for gop in 1u32..=6 {
            // Deliver IDR at frame 0 (plus occasionally inject an obsolete frame from gop - 1)
            let (idr, idr_data) = mk(gop, 0, VIDEO_FLAG_KEYFRAME);
            if let Some((h, _)) = reorder.push_at(sim_t, idr, idr_data) {
                delivered.push((h.gop_id, h.frame_id, h.is_keyframe()));
            }
            if gop > 1 {
                // Late obsolete frame from previous GOP MUST be dropped silently
                let (stale, stale_data) = mk(gop - 1, 99, 0);
                assert!(reorder.push_at(sim_t, stale, stale_data).is_none());
            }

            // Build 48 frames in this GOP with deterministic reordering, disposable resets & drops
            let mut batch: Vec<(u32, u8, bool, bool)> = (1u32..=48)
                .map(|fid| {
                    let roll = next_u64() % 20;
                    let is_disp = fid % 3 == 0;
                    let flags = if is_disp { VIDEO_FLAG_DISPOSABLE } else { 0 };
                    let drop_disp = is_disp && roll < 4; // 20% disposable resets
                    let drop_ref = !is_disp && roll == 19; // 5% non-disposable loss
                    (fid, flags, drop_disp, drop_ref)
                })
                .collect();

            // Locally swap adjacent pairs deterministically to simulate Wi-Fi stream reordering
            for idx in (0..batch.len().saturating_sub(1)).step_by(3) {
                if (next_u64() & 1) == 1 {
                    batch.swap(idx, idx + 1);
                }
            }

            for (fid, flags, drop_disp, drop_ref) in batch {
                sim_t += Duration::from_millis(4);
                if drop_disp {
                    reorder.mark_disposable_dropped(gop, fid);
                } else if !drop_ref {
                    let (hdr, data) = mk(gop, fid, flags);
                    if let Some((h, _)) = reorder.push_at(sim_t, hdr, data) {
                        delivered.push((h.gop_id, h.frame_id, h.is_keyframe()));
                    }
                }
                while let Some((h, _)) =
                    reorder.pop_ready().or_else(|| reorder.pop_timed_out(sim_t))
                {
                    delivered.push((h.gop_id, h.frame_id, h.is_keyframe()));
                }
            }

            // Advance past VIDEO_REORDER_TIMEOUT to flush any trailing buffered gap before next GOP IDR
            sim_t += VIDEO_REORDER_TIMEOUT;
            while let Some((h, _)) = reorder.pop_ready().or_else(|| reorder.pop_timed_out(sim_t)) {
                delivered.push((h.gop_id, h.frame_id, h.is_keyframe()));
            }
        }

        // Invariant check: delivered frames MUST be strictly monotonic in (gop_id, frame_id)
        // and every GOP IDR must have been delivered without hanging!
        assert!(
            delivered.len() >= 200,
            "expected >=200 delivered frames under chaos, got {}",
            delivered.len()
        );
        let mut idrs = 0usize;
        for (gop, fid, is_idr) in delivered {
            if is_idr {
                idrs += 1;
            }
            assert!(
                (gop, fid) > (last_gop, last_fid) || (last_gop == 0 && last_fid == 0),
                "out-of-order frame delivered: ({gop}, {fid}) after ({last_gop}, {last_fid})"
            );
            last_gop = gop;
            last_fid = fid;
        }
        assert_eq!(idrs, 6, "all 6 GOP IDRs must be delivered");
    }

    #[test]
    fn video_reorder_buffer_never_promotes_latest_gop_on_non_idr_timeout_or_overflow() {
        let make = |gop_id: u32, frame_id: u32, key: bool| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: (gop_id as u64) * 1_000_000 + (frame_id as u64) * 8_333,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: if key { VIDEO_FLAG_KEYFRAME } else { 0 },
        };

        let t0 = Instant::now();
        let mut buf = VideoReorderBuffer::default();

        // 1. Establish GOP 1 with IDR (1, 0)
        let f10 = buf
            .push_at(t0, make(1, 0, true), Bytes::from_static(b"g1-idr"))
            .expect("gop 1 IDR must emit immediately");
        assert_eq!((f10.0.gop_id, f10.0.frame_id), (1, 0));
        assert_eq!(buf.latest_gop, 1);

        // 2. Future-GOP P-frame (2, 1) arrives before IDR (2, 0)
        assert!(
            buf.push_at(t0, make(2, 1, false), Bytes::from_static(b"g2-p1"))
                .is_none()
        );
        assert_eq!(buf.latest_gop, 1);
        assert!(
            buf.next_gap_deadline_with(VIDEO_REORDER_TIMEOUT_MAX)
                .is_none(),
            "future-GOP deltas must not arm current-GOP gap timer"
        );

        // 3. Advance clock well past VIDEO_REORDER_TIMEOUT_MAX before (2, 0) IDR arrives:
        //    pop_timed_out_with MUST NOT promote latest_gop or emit (2, 1) ahead of IDR!
        let t_late = t0 + VIDEO_REORDER_TIMEOUT_MAX + Duration::from_millis(100);
        assert!(
            buf.pop_timed_out_with(t_late, VIDEO_REORDER_TIMEOUT_MAX)
                .is_none(),
            "pop_timed_out_with must never emit future-GOP non-IDR frame"
        );
        assert_eq!(
            buf.latest_gop, 1,
            "latest_gop must remain 1 until a real IDR for GOP 2 arrives"
        );

        // 4. Even flooding > MAX_VIDEO_REORDER_FRAMES future-GOP P-frames without IDR
        //    must NEVER promote latest_gop or emit any non-IDR frame!
        for fid in 2..=(MAX_VIDEO_REORDER_FRAMES as u32 + 12) {
            assert!(
                buf.push_at(t_late, make(2, fid, false), Bytes::from_static(b"g2-p"))
                    .is_none(),
                "future-GOP overflow must never emit non-IDR frame fid={fid}"
            );
            assert_eq!(buf.latest_gop, 1);
        }
        assert!(buf.future_gop_buffered.len() <= MAX_VIDEO_REORDER_FRAMES);

        // 5. Delayed IDR (2, 0) arrives: delivers (2, 0) first, then (2, 1) in strict order!
        let f20 = buf
            .push_at(t_late, make(2, 0, true), Bytes::from_static(b"g2-idr"))
            .expect("gop 2 IDR must emit immediately");
        assert_eq!((f20.0.gop_id, f20.0.frame_id), (2, 0));
        assert_eq!(buf.latest_gop, 2);

        let f21 = buf
            .pop_ready()
            .expect("buffered (2, 1) must be delivered strictly after (2, 0) IDR");
        assert_eq!((f21.0.gop_id, f21.0.frame_id), (2, 1));
    }

    #[tokio::test]
    async fn send_video_state_recovers_gop_0_stall_and_aborts_obsolete_open_uni_race() {
        let make = |gop_id: u32, frame_id: u32, key: bool| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: (gop_id as u64) * 1_000_000 + (frame_id as u64) * 8_333,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: if key { VIDEO_FLAG_KEYFRAME } else { 0 },
        };

        // Part 1: Verify gop_id = 0 stall (> REF_FRAME_STALL_MS) sets needs_idr = true exactly once
        let mut state = SendVideoState::default();
        let t0 = Instant::now();
        let rtt = Duration::from_millis(20);
        let (ep0, needs_idr_0) = state
            .prepare_frame(&make(0, 0, true), t0, rtt)
            .expect("gop 0 IDR must be accepted");
        assert!(!needs_idr_0);
        assert_eq!(state.active_gop, Some(0));

        // Simulate an unfinished in-flight non-keyframe reference frame on GOP 0
        let stalled_task = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let stalled_abort = stalled_task.abort_handle();
        state.in_flight.push(InFlightStream {
            gop_id: 0,
            is_keyframe: false,
            is_disposable: false,
            payload_bytes: 16 * 1024,
            started_at: t0,
            abort_handle: stalled_abort.clone(),
        });

        let t_stalled = t0 + Duration::from_millis(REF_FRAME_STALL_MS + 50);
        let (ep1, needs_idr_1) = state
            .prepare_frame(&make(0, 1, false), t_stalled, rtt)
            .expect("gop 0 P-frame must be accepted");
        assert_eq!(ep1, ep0);
        assert!(
            needs_idr_1,
            "stalled reference frame on gop_id=0 (> REF_FRAME_STALL_MS) MUST set needs_idr=true"
        );

        // Subsequent P-frame still on GOP 0 must NOT re-fire duplicate IDR signal
        let (_, needs_idr_dup) = state
            .prepare_frame(
                &make(0, 2, false),
                t_stalled + Duration::from_millis(20),
                rtt,
            )
            .unwrap();
        assert!(
            !needs_idr_dup,
            "GOP 0 must signal needs_idr at most once per GOP"
        );
        stalled_abort.abort();

        // Part 2: Real QUIC loopback race — obsolete gop=1 P-frame awaiting open_uni() while
        // gop=2 IDR completes MUST be reset/aborted rather than transmitted.
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let (srv_done_tx, srv_done_rx) = tokio::sync::oneshot::channel::<()>();
        let srv_task = tokio::spawn(async move {
            let sess = Arc::new(server.accept().await.expect("accept"));
            let _ = sess.recv_control().await.unwrap();

            // Send initial GOP 1 IDR so active_gop = Some(1)
            sess.send_video_frame(make(1, 0, true), Bytes::from_static(b"g1-idr"))
                .await
                .unwrap();

            // Start GOP 1 P-frame (1, 1) and pause it right before `open_uni().await`
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
            let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
            let sess_p = sess.clone();
            let p_task = tokio::spawn(async move {
                sess_p
                    .send_video_frame_inner(
                        make(1, 1, false),
                        Bytes::from_static(b"STALE_GOP1_P1_MUST_NOT_TRANSMIT"),
                        Some((entered_tx, release_rx)),
                    )
                    .await
                    .unwrap()
            });

            // Wait until gop=1 P-frame has unlocked send_video_state before open_uni()
            entered_rx.await.unwrap();

            // Concurrently send GOP 2 IDR -> bumps active_gop to Some(2) & increments gop_epoch!
            sess.send_video_frame(make(2, 0, true), Bytes::from_static(b"g2-idr"))
                .await
                .unwrap();

            // Now release the stalled gop=1 P-frame -> it opens uni-stream, sees obsolete epoch,
            // and MUST reset it without transmitting payload or inserting into in_flight!
            let _ = release_tx.send(());
            p_task.await.unwrap();
            assert!(
                sess.send_video_state
                    .lock()
                    .await
                    .in_flight
                    .iter()
                    .all(|item| item.gop_id >= 2),
                "obsolete gop=1 stream must never be registered in in_flight under gop=2"
            );

            // Also send GOP 2 P-frame (2, 1) so client sees clean GOP 2 continuation
            sess.send_video_frame(make(2, 1, false), Bytes::from_static(b"g2-p1"))
                .await
                .unwrap();

            let _ = srv_done_rx.await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();

        let mut received = Vec::new();
        while received.len() < 3 {
            if let ReceivedMedia::Video { header, payload } =
                tokio::time::timeout(Duration::from_secs(3), client.recv_media())
                    .await
                    .unwrap()
                    .unwrap()
            {
                assert_ne!(
                    &payload[..],
                    b"STALE_GOP1_P1_MUST_NOT_TRANSMIT",
                    "obsolete gop=1 frame racing open_uni() behind gop=2 IDR must NEVER be transmitted"
                );
                received.push((header.gop_id, header.frame_id));
                if (header.gop_id, header.frame_id) == (2, 1) {
                    break;
                }
            }
        }
        assert!(
            received.contains(&(2, 0)),
            "gop=2 IDR must arrive: {received:?}"
        );
        assert!(
            received.contains(&(2, 1)),
            "gop=2 P1 must arrive: {received:?}"
        );
        assert!(
            !received.contains(&(1, 1)),
            "obsolete (1, 1) must never arrive: {received:?}"
        );

        let _ = srv_done_tx.send(());
        client.close();
        srv_task.await.unwrap();
    }

    #[tokio::test]
    async fn server_accept_concurrent_preauth_not_blocked_by_stalled_or_2mib_rogue_peers() {
        let cert_dir = std::env::temp_dir().join(format!(
            "vela_preauth_dos_test_{}_{}",
            std::process::id(),
            TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&cert_dir);

        let server =
            Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), Some(&cert_dir)).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let token = server.pairing_token();
        let pinned = parse_fingerprint_hex(&fp).unwrap();

        let srv_ref = server.clone();
        let srv_task = tokio::spawn(async move {
            let sess = srv_ref
                .accept()
                .await
                .expect("valid pinned client must be accepted while rogue peers stall");
            let hello = sess.recv_control().await.expect("prefetched Hello");
            assert!(matches!(hello, ControlMessage::Hello { .. }));
            sess.send_control(&ControlMessage::HelloAck {
                protocol_version: PROTOCOL_VERSION,
                host_name: "HardenedMac".into(),
                display_width: 1280,
                display_height: 720,
                scale: 2,
                orientation: Orientation::Landscape,
                active_codec: VideoCodec::Hevc,
            })
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        });

        // Helper to dial raw quinn connection without calling open_bi() automatically
        let dial_raw = |addr: SocketAddr, pinned: [u8; 32]| async move {
            let rogue_id = ClientIdentity::generate_ephemeral().unwrap();
            let (udp_sock, is_dual_stack_v6) = create_client_udp_socket(true).unwrap();
            let mut ep = Endpoint::new(
                EndpointConfig::default(),
                None,
                udp_sock,
                Arc::new(quinn::TokioRuntime),
            )
            .unwrap();
            let (mut cfg, _) =
                tls::build_client_config_with_identity(Some(pinned), &rogue_id).unwrap();
            cfg.transport_config(build_transport_config());
            ep.set_default_client_config(cfg);
            let dial_addr = match (is_dual_stack_v6, addr) {
                (true, SocketAddr::V4(v4)) => {
                    SocketAddr::V6(SocketAddrV6::new(v4.ip().to_ipv6_mapped(), v4.port(), 0, 0))
                }
                _ => addr,
            };
            let conn = ep.connect(dial_addr, "vela.local").unwrap().await.unwrap();
            (ep, conn)
        };

        // Rogue Peer 1: completes QUIC handshake and stalls forever without opening Stream-0
        let (_ep1, rogue1) = dial_raw(addr, pinned).await;

        // Rogue Peer 2: opens Stream-0, sends a 0x00200000 (2 MiB) length prefix and stalls
        let (_ep2, rogue2) = dial_raw(addr, pinned).await;
        let (mut r2_send, mut r2_recv) = rogue2.open_bi().await.unwrap();
        r2_send
            .write_all(&0x0020_0000u32.to_be_bytes())
            .await
            .unwrap();

        // Rogue Peer 3: sends a valid small length prefix with non-Hello discriminant (Ping = 15)
        let (_ep3, rogue3) = dial_raw(addr, pinned).await;
        let (mut r3_send, mut r3_recv) = rogue3.open_bi().await.unwrap();
        let ping_bytes = encode_control(&ControlMessage::Ping { ts_us: 123 }).unwrap();
        assert_ne!(ping_bytes[4], 0, "Ping discriminant must be non-zero");
        r3_send.write_all(&ping_bytes).await.unwrap();

        // Give rogue peers a brief head start so server definitely begins handling them first
        tokio::time::sleep(Duration::from_millis(30)).await;

        // Valid pinned client connects concurrently and MUST succeed in < 1s!
        let valid_id = ClientIdentity::generate_ephemeral().unwrap();
        let started = Instant::now();
        let (valid_client, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &valid_id, Duration::from_secs(2))
                .await
                .expect("valid pinned client connect");
        valid_client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "ValidClient".into(),
                width: 1280,
                height: 720,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: Some(token),
                client_id: Some("valid-1".into()),
            })
            .await
            .unwrap();
        let ack = tokio::time::timeout(Duration::from_secs(1), valid_client.recv_control())
            .await
            .expect("valid client MUST complete handshake within <1s despite stalled rogue peers")
            .expect("HelloAck");
        assert!(matches!(ack, ControlMessage::HelloAck { .. }));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "valid client took {:?} (>= 1s)",
            started.elapsed()
        );

        // Verify Rogue Peer 2 (2 MiB prefix) and Rogue Peer 3 (non-Hello discriminant) were rejected immediately
        let mut tmp = [0u8; 1];
        assert!(
            tokio::time::timeout(Duration::from_millis(500), r2_recv.read(&mut tmp))
                .await
                .expect(
                    "2 MiB pre-auth prefix must be rejected immediately without waiting for timeout"
                )
                .is_err()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(500), r3_recv.read(&mut tmp))
                .await
                .expect("non-Hello pre-auth discriminant must be rejected immediately")
                .is_err()
        );

        rogue1.close(0u32.into(), b"done");
        rogue2.close(0u32.into(), b"done");
        rogue3.close(0u32.into(), b"done");
        valid_client.close();
        srv_task.await.unwrap();
        server.close();
        let _ = std::fs::remove_dir_all(&cert_dir);
    }

    #[tokio::test]
    async fn uni_stream_demux_handles_520_unpolled_binary_assets_and_truncated_8mib_header() {
        use vela_protocol::{AssetKind, AudioCodec};

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.expect("accept");
            let _ = sess.recv_control().await.unwrap();

            // 1. FIRST (while asset_tx is completely empty!) send a truncated BinaryAsset header
            //    claiming full MAX_BINARY_ASSET_BYTES (8 MiB) followed immediately by stream EOF
            //    (0 payload bytes) -> exercises `read_exact_into_incremental` without allocating 8 MiB!
            {
                let mut uni = sess.conn.open_uni().await.unwrap();
                let mut head = BytesMut::new();
                AssetFrameHeader {
                    asset_kind: AssetKind::WindowThumbnail,
                    asset_id: 9999,
                    flags: 0,
                    payload_len: MAX_BINARY_ASSET_BYTES as u32,
                }
                .encode(&mut head);
                uni.write_all(&head).await.unwrap();
                uni.finish();
            }

            // 2. Flood 520 BinaryAsset (0x07) streams (> max_concurrent_uni_streams = 512)
            //    to a client that NEVER polls recv_binary_asset().
            for i in 0..520u64 {
                // Streams dropped via STOP_SENDING may return write error on large payloads,
                // so ignore per-asset send errors on shed streams.
                let _ = sess
                    .send_binary_asset(
                        AssetFrameHeader {
                            asset_kind: AssetKind::AppIcon,
                            asset_id: i,
                            flags: 0,
                            payload_len: 0,
                        },
                        Bytes::from_static(b"tiny-icon-bytes"),
                    )
                    .await;
            }

            // 3. Send real AudioFrame (0x03) + VideoFrame (0x01) — MUST be delivered promptly!
            sess.send_audio_frame(
                AudioFrameHeader {
                    seq: 42,
                    pts_us: 100_000,
                    sample_rate: 48_000,
                    channels: 2,
                    codec: AudioCodec::Opus,
                },
                Bytes::from_static(b"TIMELY_OPUS_AFTER_520_ASSETS"),
            )
            .await
            .expect("send audio after 520 unpolled BinaryAssets");

            sess.send_video_frame(
                VideoFrameHeader {
                    gop_id: 1,
                    frame_id: 0,
                    pts_us: 116_666,
                    width: 1920,
                    height: 1080,
                    codec: VideoCodec::Hevc,
                    flags: VIDEO_FLAG_KEYFRAME,
                },
                Bytes::from_static(b"TIMELY_VIDEO_AFTER_520_ASSETS"),
            )
            .await
            .expect("send video after 520 unpolled BinaryAssets");

            tokio::time::sleep(Duration::from_millis(150)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();

        // Client deliberately NEVER calls recv_binary_asset()!
        let mut got_audio = false;
        let mut got_video = false;
        while !(got_audio && got_video) {
            match tokio::time::timeout(Duration::from_secs(3), client.recv_media())
                .await
                .expect("AudioFrame & VideoFrame must arrive promptly despite 520 unpolled BinaryAssets")
                .expect("recv_media")
            {
                ReceivedMedia::Audio { header, payload } => {
                    assert_eq!(header.seq, 42);
                    assert_eq!(&payload[..], b"TIMELY_OPUS_AFTER_520_ASSETS");
                    got_audio = true;
                }
                ReceivedMedia::Video { header, payload } => {
                    assert_eq!((header.gop_id, header.frame_id), (1, 0));
                    assert_eq!(&payload[..], b"TIMELY_VIDEO_AFTER_520_ASSETS");
                    got_video = true;
                }
                ReceivedMedia::Still { .. } => {}
            }
        }
        assert!(got_audio && got_video);
        client.close();
        srv_task.await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn accept_file_stream_rejects_symlink_dest_dir() {
        let temp_root = std::env::temp_dir().join(format!(
            "vela_symlink_dest_test_{}_{}",
            std::process::id(),
            TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let real_target = temp_root.join("real_target");
        let symlink_dest = temp_root.join("evil_link");
        let src_file = temp_root.join("payload.bin");
        std::fs::create_dir_all(&real_target).unwrap();
        std::os::unix::fs::symlink(&real_target, &symlink_dest).unwrap();
        std::fs::write(&src_file, b"must-not-write-through-symlink").unwrap();

        // Direct unit check on ensure_safe_dest_dir (both direct symlink and nested non-existent subdir)
        assert!(ensure_safe_dest_dir(&symlink_dest).is_err());
        assert!(ensure_safe_dest_dir(&symlink_dest.join("nested").join("dst")).is_err());

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let symlink_srv = symlink_dest.clone();
        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.unwrap();
            let _ = sess.recv_control().await.unwrap();
            let err = sess
                .accept_file_stream(&symlink_srv)
                .await
                .expect_err("accept_file_stream must reject symlink dest_dir");
            assert!(
                err.to_string().contains("symlink") || err.to_string().contains("reparse"),
                "unexpected error: {err}"
            );
            tokio::time::sleep(Duration::from_millis(30)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        assert!(client.send_file_stream(77, &src_file).await.is_err());

        srv_task.await.unwrap();
        assert_eq!(
            std::fs::read_dir(&real_target).unwrap().count(),
            0,
            "zero files may be written through symlink dest_dir"
        );
        client.close();
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[tokio::test]
    async fn persistent_cursor_and_fast_input_survive_saturation_and_shed_flooded_streams() {
        use vela_protocol::AudioCodec;

        // Verify `read_exact_into_incremental` future stays compact (no 16 KiB stack array
        // bloating every 120fps VideoFrame/AudioFrame demux task).
        fn assert_compact_future<'a, 'b, F: std::future::Future>(
            _: fn(&'a mut QuicRecvStream, &'b mut Vec<u8>, usize) -> F,
        ) {
            assert!(
                std::mem::size_of::<F>() < 1024,
                "read_exact_into_incremental future must not hold a 16 KiB stack buffer (got {} bytes)",
                std::mem::size_of::<F>()
            );
        }
        assert_compact_future(read_exact_into_incremental);

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let (drained_cursor_tx, drained_cursor_rx) = tokio::sync::oneshot::channel::<()>();
        let (drained_fast_tx, drained_fast_rx) = tokio::sync::oneshot::channel::<()>();
        let (flood_done_tx, flood_done_rx) = tokio::sync::oneshot::channel::<()>();

        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.expect("accept");
            let _ = sess.recv_control().await.unwrap();

            // 1. Burst 80 reliable PNG CursorUpdates (> cursor_tx cap 64) while client pauses polling
            for i in 0..80u64 {
                sess.send_cursor_update(
                    CursorUpdateHeader {
                        visible: true,
                        hot_x: 1,
                        hot_y: 1,
                        width: 16,
                        height: 16,
                        x_norm: 0.5,
                        y_norm: 0.5,
                        shape_hash: i,
                        img_len: 4,
                        in_bounds: true,
                        input_echo_seq: 0,
                    },
                    Bytes::from_static(b"\x89PNG"),
                )
                .await
                .expect("burst cursor update");
            }
            // Wait for client to drain the 64 buffered updates, then verify the SAME persistent
            // 0x06 stream is still alive for update #81!
            drained_cursor_rx.await.unwrap();
            sess.send_cursor_update(
                CursorUpdateHeader {
                    visible: true,
                    hot_x: 2,
                    hot_y: 3,
                    width: 16,
                    height: 16,
                    x_norm: 0.75,
                    y_norm: 0.25,
                    shape_hash: 0xDEAD_BEEF,
                    img_len: 4,
                    in_bounds: true,
                    input_echo_seq: 0,
                },
                Bytes::from_static(b"LIVE"),
            )
            .await
            .expect("persistent CursorUpdate stream must stay alive after transient Full");

            // 2. Receive 256 buffered FastInput Scroll packets after client burst 270 (> cap 256),
            //    then signal client to send packet #271 and verify the persistent 0x05 stream survived.
            let mut count = 0usize;
            while count < 256 {
                let _ = tokio::time::timeout(Duration::from_secs(2), sess.recv_fast_input())
                    .await
                    .unwrap()
                    .unwrap();
                count += 1;
            }
            let _ = drained_fast_tx.send(());
            // Keep reading until sentinel packet `aux == 0xBEEF` arrives on the same persistent stream.
            loop {
                let pkt = tokio::time::timeout(Duration::from_secs(2), sess.recv_fast_input())
                    .await
                    .expect("persistent FastInput stream must stay alive after transient Full")
                    .unwrap();
                if pkt.aux == 0xBEEF {
                    break;
                }
            }

            // 3. Wait for rogue client to flood 520 extra FastInput uni-streams, then verify BOTH
            //    client->server uni-stream delivery (ClientAudioFrame) AND server->client AudioFrame
            //    remain completely healthy.
            flood_done_rx.await.unwrap();
            let (mic_hdr, mic_bytes) = tokio::time::timeout(
                Duration::from_secs(2),
                sess.recv_client_audio_frame(),
            )
            .await
            .expect(
                "client->server ClientAudioFrame must arrive after 520 flooded FastInput streams",
            )
            .unwrap();
            assert_eq!(mic_hdr.seq, 77);
            assert_eq!(&mic_bytes[..], b"MIC_AFTER_FAST_INPUT_FLOOD");
            sess.send_audio_frame(
                AudioFrameHeader {
                    seq: 99,
                    pts_us: 500_000,
                    sample_rate: 48_000,
                    channels: 2,
                    codec: AudioCodec::Opus,
                },
                Bytes::from_static(b"AUDIO_AFTER_FAST_INPUT_FLOOD"),
            )
            .await
            .expect("send audio after FastInput flood");

            tokio::time::sleep(Duration::from_millis(100)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();

        // Give server's 80-update cursor burst time to saturate cursor_tx (cap 64)
        tokio::time::sleep(Duration::from_millis(60)).await;
        for _ in 0..64 {
            let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
                .await
                .unwrap()
                .unwrap();
        }
        let _ = drained_cursor_tx.send(());
        loop {
            let (hdr, png) =
                tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
                    .await
                    .expect("CursorUpdate #81 must arrive on surviving persistent 0x06 stream")
                    .unwrap();
            if hdr.shape_hash == 0xDEAD_BEEF {
                assert_eq!(&png[..], b"LIVE");
                break;
            }
        }

        // Burst 270 reliable Scroll FastInput packets (> fast_input_tx cap 256)
        for i in 0..270u16 {
            client
                .send_fast_input(FastInputPacket {
                    op: FastInputOp::Scroll as u8,
                    flags: 0,
                    aux: i,
                    f0: 0.0,
                    f1: 1.0,
                    f2: 0.0,
                    f3: 0.0,
                    f4: 0.0,
                })
                .await
                .expect("burst fast input");
        }
        drained_fast_rx.await.unwrap();
        client
            .send_fast_input(FastInputPacket {
                op: FastInputOp::Scroll as u8,
                flags: 0,
                aux: 0xBEEF,
                f0: 0.0,
                f1: -1.0,
                f2: 0.0,
                f3: 0.0,
                f4: 0.0,
            })
            .await
            .expect("persistent FastInput stream must stay alive after transient Full");

        // Hold the remaining (MAX_CONCURRENT_FAST_INPUT_STREAMS - 1) permits open (1 is already
        // held by `client.fast_input_send`), then flood 520 excess raw FastInput (0x05) streams:
        // server MUST immediately shed every excess stream with STOP_SENDING(0), and dropping
        // each shed stream replenishes QUIC MAX_STREAMS so all 520 + ClientAudioFrame succeed!
        let mut held_fast_streams = Vec::new();
        for _ in 0..(MAX_CONCURRENT_FAST_INPUT_STREAMS - 1) {
            let mut uni = client.conn.open_uni().await.unwrap();
            uni.write_all(&[UniStreamKind::FastInput as u8])
                .await
                .unwrap();
            held_fast_streams.push(uni);
        }
        // Let server demuxer acquire all 4 FastInput permits
        tokio::time::sleep(Duration::from_millis(30)).await;

        // Verify an excess FastInput stream immediately receives STOP_SENDING(0) from server
        {
            let mut excess = client.conn.open_uni().await.unwrap();
            excess
                .write_all(&[UniStreamKind::FastInput as u8])
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(1), excess.stopped())
                .await
                .expect("excess FastInput stream (> 4 concurrent) must receive STOP_SENDING(0)");
        }

        // Flood 520 excess FastInput streams (exceeding max_concurrent_uni_streams = 512)
        for _ in 0..520 {
            let mut uni = tokio::time::timeout(Duration::from_secs(2), client.conn.open_uni())
                .await
                .expect("flooded FastInput streams must be shed so uni-stream quota never exhausts")
                .unwrap();
            let _ = uni.write_all(&[UniStreamKind::FastInput as u8]).await;
            uni.finish();
        }
        let _ = flood_done_tx.send(());
        client
            .send_client_audio_frame(
                AudioFrameHeader {
                    seq: 77,
                    pts_us: 400_000,
                    sample_rate: 48_000,
                    channels: 1,
                    codec: AudioCodec::Opus,
                },
                Bytes::from_static(b"MIC_AFTER_FAST_INPUT_FLOOD"),
            )
            .await
            .expect(
                "client->server ClientAudioFrame must succeed after 520 flooded FastInput streams",
            );

        match tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("AudioFrame must arrive promptly after 520 flooded FastInput streams")
            .unwrap()
        {
            ReceivedMedia::Audio { header, payload } => {
                assert_eq!(header.seq, 99);
                assert_eq!(&payload[..], b"AUDIO_AFTER_FAST_INPUT_FLOOD");
            }
            other => panic!("expected AudioFrame, got {other:?}"),
        }

        drop(held_fast_streams);
        client.close();
        srv_task.await.unwrap();
    }

    #[tokio::test]
    async fn send_video_state_idr_budget_exempts_draining_idr_and_aborts_expired_idr() {
        let make = |gop_id: u32, frame_id: u32, key: bool| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: (gop_id as u64) * 1_000_000 + (frame_id as u64) * 33_333,
            width: 2560,
            height: 1600,
            codec: VideoCodec::Hevc,
            flags: if key { VIDEO_FLAG_KEYFRAME } else { 0 },
        };

        // Formula sanity: max(600ms, 4*rtt + payload/150_000 B/s) clamped to [600ms, 1800ms].
        assert_eq!(
            compute_idr_stall_budget_ms(Duration::from_millis(5), 10_000),
            600
        );
        assert_eq!(
            compute_idr_stall_budget_ms(Duration::from_millis(50), 120_000),
            1_000
        );
        assert_eq!(
            compute_idr_stall_budget_ms(Duration::from_millis(60), 350 * 1024),
            1_800
        );

        let mut state = SendVideoState::default();
        let t0 = Instant::now();
        let rtt = Duration::from_millis(60);

        // Start GOP 1 with an actively draining 350 KB IDR (budget = 1800ms).
        let (_, needs_idr_0) = state.prepare_frame(&make(1, 0, true), t0, rtt).unwrap();
        assert!(!needs_idr_0);
        let idr_task = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let idr_abort = idr_task.abort_handle();
        state.in_flight.push(InFlightStream {
            gop_id: 1,
            is_keyframe: true,
            is_disposable: false,
            payload_bytes: 350 * 1024,
            started_at: t0,
            abort_handle: idr_abort.clone(),
        });

        // Push a P-frame at t0 + 33ms queued behind the actively draining IDR.
        let p_task = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let p_abort = p_task.abort_handle();
        let (_, needs_idr_p1) = state
            .prepare_frame(&make(1, 1, false), t0 + Duration::from_millis(33), rtt)
            .unwrap();
        assert!(!needs_idr_p1);
        state.in_flight.push(InFlightStream {
            gop_id: 1,
            is_keyframe: false,
            is_disposable: false,
            payload_bytes: 12 * 1024,
            started_at: t0 + Duration::from_millis(33),
            abort_handle: p_abort.clone(),
        });

        // Well past REF_FRAME_STALL_MS (200ms) while 350 KB IDR is still within 1800ms budget:
        // MUST NOT falsely flag needs_idr!
        for elapsed_ms in [250u64, 600, 1_200, 1_750] {
            let (_, needs_idr) = state
                .prepare_frame(
                    &make(1, 2, false),
                    t0 + Duration::from_millis(elapsed_ms),
                    rtt,
                )
                .unwrap();
            assert!(
                !needs_idr,
                "actively draining 350 KB IDR must not trigger false stall at {elapsed_ms}ms"
            );
        }

        // If a replacement GOP 2 IDR arrives at t0 + 400ms while GOP 1's IDR is still within its
        // budget, GOP 1's obsolete P-frame is aborted immediately, while GOP 1's actively draining
        // IDR is NOT aborted with RESET_STREAM(1)!
        let (_, needs_idr_g2) = state
            .prepare_frame(&make(2, 0, true), t0 + Duration::from_millis(400), rtt)
            .unwrap();
        assert!(!needs_idr_g2);
        tokio::task::yield_now().await;
        assert!(
            p_abort.is_finished(),
            "obsolete GOP 1 P-frame must be aborted on GOP 2 IDR"
        );
        assert!(
            !idr_abort.is_finished(),
            "actively draining GOP 1 IDR within budget must NOT be aborted on GOP 2 IDR"
        );
        assert_eq!(state.draining_prior_idrs.len(), 1);
        assert!(state.in_flight.iter().all(|item| item.gop_id >= 2));

        // Once GOP 1's prior IDR exceeds its 1800ms budget, it IS cleanly aborted without blaming GOP 2.
        let (_, needs_idr_g2_p1) = state
            .prepare_frame(&make(2, 1, false), t0 + Duration::from_millis(1_850), rtt)
            .unwrap();
        assert!(!needs_idr_g2_p1);
        tokio::task::yield_now().await;
        assert!(
            idr_abort.is_finished(),
            "prior IDR past its 1800ms budget must be aborted"
        );
        assert!(state.draining_prior_idrs.is_empty());

        // Conversely, an active GOP 2 IDR that truly stalls past its 1800ms budget MUST flag needs_idr.
        let stalled_idr = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let stalled_idr_abort = stalled_idr.abort_handle();
        let t_g2 = t0 + Duration::from_millis(2_000);
        state.in_flight.push(InFlightStream {
            gop_id: 2,
            is_keyframe: true,
            is_disposable: false,
            payload_bytes: 350 * 1024,
            started_at: t_g2,
            abort_handle: stalled_idr_abort.clone(),
        });
        let (_, stalled_past_budget) = state
            .prepare_frame(&make(2, 2, false), t_g2 + Duration::from_millis(1_850), rtt)
            .unwrap();
        assert!(
            stalled_past_budget,
            "stalled active IDR exceeding its 1800ms budget must trigger needs_idr"
        );
        stalled_idr_abort.abort();
    }

    #[tokio::test]
    async fn send_video_4mbps_high_rtt_quic_delivers_350kb_idr_without_stall_abort_or_abr_collapse()
    {
        use std::collections::VecDeque;

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let srv_addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        // Real UDP rate-limiter + latency shaper proxy: 4 Mbps server->client + 60ms RTT (30ms each way).
        let front_sock = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let back_sock = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let proxy_addr = front_sock.local_addr().unwrap();
        let client_addr_slot: Arc<std::sync::Mutex<Option<SocketAddr>>> =
            Arc::new(std::sync::Mutex::new(None));

        let (c2s_tx, mut c2s_rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
        let (s2c_tx, mut s2c_rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();

        let front_rx_sock = front_sock.clone();
        let client_slot_w = client_addr_slot.clone();
        let c2s_read_task = tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            while let Ok((n, from)) = front_rx_sock.recv_from(&mut buf).await {
                *client_slot_w.lock().unwrap_or_else(|e| e.into_inner()) = Some(from);
                let _ = c2s_tx.send((
                    Instant::now() + Duration::from_millis(30),
                    buf[..n].to_vec(),
                ));
            }
        });
        let back_tx_sock = back_sock.clone();
        let c2s_write_task = tokio::spawn(async move {
            let mut q: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
            loop {
                if let Some((due, _)) = q.front().cloned() {
                    tokio::select! {
                        biased;
                        msg = c2s_rx.recv() => match msg {
                            Some(item) => q.push_back(item),
                            None => break,
                        },
                        _ = tokio::time::sleep_until(tokio::time::Instant::from_std(due)) => {
                            if let Some((_, pkt)) = q.pop_front() {
                                let _ = back_tx_sock.send_to(&pkt, srv_addr).await;
                            }
                        }
                    }
                } else {
                    match c2s_rx.recv().await {
                        Some(item) => q.push_back(item),
                        None => break,
                    }
                }
            }
        });

        // 4 Mbps = 500_000 bytes/sec downlink serialization + 30ms one-way propagation delay.
        let back_rx_sock = back_sock.clone();
        let s2c_read_task = tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            let mut next_wire_free = Instant::now();
            while let Ok((n, _)) = back_rx_sock.recv_from(&mut buf).await {
                let now = Instant::now();
                let ser_time = Duration::from_secs_f64((n as f64 * 8.0) / 4_000_000.0);
                next_wire_free = next_wire_free.max(now) + ser_time;
                let deliver_at = next_wire_free + Duration::from_millis(30);
                let _ = s2c_tx.send((deliver_at, buf[..n].to_vec()));
            }
        });
        let front_tx_sock = front_sock.clone();
        let client_slot_r = client_addr_slot.clone();
        let s2c_write_task = tokio::spawn(async move {
            let mut q: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
            loop {
                if let Some((due, _)) = q.front().cloned() {
                    tokio::select! {
                        biased;
                        msg = s2c_rx.recv() => match msg {
                            Some(item) => q.push_back(item),
                            None => break,
                        },
                        _ = tokio::time::sleep_until(tokio::time::Instant::from_std(due)) => {
                            if let Some((_, pkt)) = q.pop_front() {
                                let dst = *client_slot_r.lock().unwrap_or_else(|e| e.into_inner());
                                if let Some(dst) = dst {
                                    let _ = front_tx_sock.send_to(&pkt, dst).await;
                                }
                            }
                        }
                    }
                } else {
                    match s2c_rx.recv().await {
                        Some(item) => q.push_back(item),
                        None => break,
                    }
                }
            }
        });

        let idr_len = 350 * 1024;
        let idr_payload = Bytes::from(vec![0x5Au8; idr_len]);
        let p_payload = Bytes::from(vec![0x3Cu8; 8 * 1024]);
        let total_p_frames = 12u32;

        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
        let idr_for_srv = idr_payload.clone();
        let p_for_srv = p_payload.clone();
        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.expect("accept over 4Mbps proxy");
            let _ = sess.recv_control().await.unwrap();

            let mut abr = AbrController::new(12_000);
            let mut prev_stats = sess.connection_stats_snapshot();
            let mut min_abr_kbps = 12_000u32;

            // Feed 350 KB IDR (takes ~700ms on 4 Mbps link, well above 200ms P-frame stall timer!)
            let stalled_idr = sess
                .send_video_frame(
                    VideoFrameHeader {
                        gop_id: 1,
                        frame_id: 0,
                        pts_us: 0,
                        width: 2560,
                        height: 1600,
                        codec: VideoCodec::Hevc,
                        flags: VIDEO_FLAG_KEYFRAME,
                    },
                    idr_for_srv,
                )
                .await
                .expect("send 350KB IDR");
            assert!(!stalled_idr, "initial 350KB IDR must not flag stall");

            // Follow with 33ms-paced P-frames while IDR actively drains across the 4 Mbps link.
            for fid in 1..=total_p_frames {
                tokio::time::sleep(Duration::from_millis(33)).await;
                let stalled = sess
                    .send_video_frame(
                        VideoFrameHeader {
                            gop_id: 1,
                            frame_id: fid,
                            pts_us: u64::from(fid) * 33_333,
                            width: 2560,
                            height: 1600,
                            codec: VideoCodec::Hevc,
                            flags: 0,
                        },
                        p_for_srv.clone(),
                    )
                    .await
                    .expect("send P-frame");
                assert!(
                    !stalled,
                    "P-frame {fid} must NOT falsely flag needs_idr while 350KB IDR drains at 4 Mbps"
                );
                if fid % 4 == 0 {
                    let cur = sess.connection_stats_snapshot();
                    let action = abr.on_network_sample(
                        TransportStatsSample {
                            rtt: sess.rtt(),
                            lost_packets_delta: cur.0.saturating_sub(prev_stats.0),
                            sent_packets_delta: cur.1.saturating_sub(prev_stats.1),
                            congestion_events_delta: cur.2.saturating_sub(prev_stats.2),
                            ..Default::default()
                        },
                        stalled,
                    );
                    prev_stats = cur;
                    min_abr_kbps = min_abr_kbps.min(action.target_bitrate_kbps);
                }
            }

            assert!(
                min_abr_kbps > crate::abr::ABR_MIN_KBPS,
                "ABR must not collapse to 2 Mbps floor during normal 350KB IDR drain (min={min_abr_kbps})"
            );

            let _ = done_rx.await;
            server.close();
        });

        let (client, _, _) = connect_race(&[proxy_addr], Some(&fp), Duration::from_secs(5))
            .await
            .expect("connect via 4Mbps proxy");
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();

        let mut received_frames = Vec::new();
        while received_frames.len() <= total_p_frames as usize {
            if let ReceivedMedia::Video { header, payload } =
                tokio::time::timeout(Duration::from_secs(8), client.recv_media())
                    .await
                    .expect("complete 350KB IDR + P-frames must arrive over 4Mbps/60ms QUIC")
                    .expect("recv_media")
            {
                if header.frame_id == 0 {
                    assert!(header.is_keyframe());
                    assert_eq!(
                        payload.len(),
                        idr_len,
                        "350KB IDR must arrive intact without RESET_STREAM(1) abort"
                    );
                } else {
                    assert_eq!(payload.len(), p_payload.len());
                }
                received_frames.push((header.gop_id, header.frame_id));
            }
        }
        let expected: Vec<(u32, u32)> = (0..=total_p_frames).map(|f| (1, f)).collect();
        assert_eq!(received_frames, expected);

        let _ = done_tx.send(());
        client.close();
        srv_task.await.unwrap();
        c2s_read_task.abort();
        c2s_write_task.abort();
        s2c_read_task.abort();
        s2c_write_task.abort();
    }

    #[tokio::test]
    async fn send_file_stream_with_progress_emits_throttled_monotonic_updates() {
        let temp_root = std::env::temp_dir().join(format!(
            "vela_file_progress_test_{}_{}",
            std::process::id(),
            TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let dest_dir = temp_root.join("recv");
        std::fs::create_dir_all(&dest_dir).unwrap();
        let src_file = temp_root.join("large_2mib.bin");

        // 2 MiB + 128 KiB -> guarantees >= 4 intermediate >=512 KiB progress callbacks.
        let file_len = 2 * 1024 * 1024 + 128 * 1024;
        let payload: Vec<u8> = (0..file_len)
            .map(|i: usize| (i.wrapping_mul(31) & 0xFF) as u8)
            .collect();
        std::fs::write(&src_file, &payload).unwrap();

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let dest_for_srv = dest_dir.clone();
        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.unwrap();
            let _ = sess.recv_control().await.unwrap();
            let res = sess.accept_file_stream(&dest_for_srv).await.unwrap();
            tokio::time::sleep(Duration::from_millis(30)).await;
            server.close();
            res
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();

        let mut progress_events: Vec<(u64, u64)> = Vec::new();
        let (sent_bytes, sent_sha) = client
            .send_file_stream_with_progress(404, &src_file, |bytes_done, total_bytes| {
                progress_events.push((bytes_done, total_bytes));
            })
            .await
            .expect("send_file_stream_with_progress");

        assert_eq!(sent_bytes, file_len as u64);
        assert!(
            progress_events.len() >= 3,
            "expected >= 3 intermediate throttled progress events for 2.125 MiB file, got {progress_events:?}"
        );
        let mut prev_done = 0u64;
        for &(done, total) in &progress_events {
            assert_eq!(total, file_len as u64);
            assert!(done > prev_done && done < total);
            prev_done = done;
        }

        let (recv_id, recv_path, recv_bytes, recv_sha) = srv_task.await.unwrap();
        assert_eq!(recv_id, 404);
        assert_eq!(recv_bytes, file_len as u64);
        assert_eq!(recv_sha, sent_sha);
        assert_eq!(std::fs::read(&recv_path).unwrap(), payload);

        client.close();
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[tokio::test]
    async fn recv_control_is_cancel_safe_under_select_timer_with_256kib_clipboard_and_ping() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        const ITERATIONS: usize = 6;
        const PAYLOAD_BYTES: usize = 256 * 1024;

        let make_payload = |tag: &str, iter: usize| -> String {
            let prefix = format!("{tag}-{iter:02}-");
            let fill = ((b'a' + (iter as u8 % 26)) as char).to_string();
            let mut s = String::with_capacity(PAYLOAD_BYTES);
            s.push_str(&prefix);
            s.push_str(&fill.repeat(PAYLOAD_BYTES - prefix.len()));
            assert_eq!(s.len(), PAYLOAD_BYTES);
            s
        };

        let srv_task = tokio::spawn(async move {
            let srv = server.accept().await.expect("accept loopback client");
            // QUIC `open_bi()` materializes Stream 0 on the peer upon the client's first write.
            let init = srv
                .recv_control()
                .await
                .expect("receive client Stream-0 kickoff Ping");
            assert!(matches!(init, ControlMessage::Ping { ts_us: 1 }));

            // Phase 1: Standard `send_control` 256 KiB ClipboardPush + Ping with 8ms timer active.
            for i in 0..ITERATIONS {
                let text = make_payload("std", i);
                srv.send_control(&ControlMessage::ClipboardPush { text })
                    .await
                    .expect("send standard 256KiB clipboard");
                tokio::time::sleep(Duration::from_millis(12)).await;
                srv.send_control(&ControlMessage::Ping {
                    ts_us: 10_000 + i as u64,
                })
                .await
                .expect("send standard ping");
            }

            // Phase 2: Fragmented wire writes forcing deterministic mid-header & mid-body
            // cancellations of `VelaSession::recv_control()` across an 8ms select timer.
            for i in 0..ITERATIONS {
                let text = make_payload("frag", i);
                let clip_wire = encode_control(&ControlMessage::ClipboardPush { text }).unwrap();
                let ping_wire = encode_control(&ControlMessage::Ping {
                    ts_us: 20_000 + i as u64,
                })
                .unwrap();
                assert!(clip_wire.len() > 256 * 1024);
                assert!(ping_wire.len() > 4);

                let mid = 4 + 128 * 1024;
                let mut combined = Vec::with_capacity(clip_wire.len() + ping_wire.len());
                combined.extend_from_slice(&clip_wire);
                combined.extend_from_slice(&ping_wire);

                let cuts = [2usize, 4 + 19, mid, clip_wire.len() + 1, combined.len()];
                let mut offset = 0usize;
                for end in cuts {
                    {
                        let mut send = srv.ctrl_send.lock().await;
                        send.write_all(&combined[offset..end])
                            .await
                            .expect("write fragmented control chunk");
                    }
                    offset = end;
                    if offset < combined.len() {
                        tokio::time::sleep(Duration::from_millis(12)).await;
                    }
                }
            }

            // Hold server open until client finishes reading and closes.
            let _ = tokio::time::timeout(Duration::from_secs(5), srv.recv_control()).await;
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(5))
            .await
            .expect("connect loopback client");
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .expect("open Stream 0 toward server");

        let mut ticker = tokio::time::interval(Duration::from_millis(8));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let expected_total = ITERATIONS * 2 * 2;
        let mut received = Vec::with_capacity(expected_total);
        let mut ticks: usize = 0;

        let recv_loop = async {
            while received.len() < expected_total {
                tokio::select! {
                    msg = client.recv_control() => {
                        received.push(msg.expect("recv_control must never error on cancellation"));
                    }
                    _ = ticker.tick() => {
                        // Branch wins -> drops & cancels in-flight `client.recv_control()` future.
                        ticks += 1;
                    }
                }
            }
        };

        tokio::time::timeout(Duration::from_secs(10), recv_loop)
            .await
            .expect("cancel-safe recv_control loop must complete without hanging");

        assert!(
            ticks > 0,
            "8ms select timer must fire at least once to exercise recv_control cancellation"
        );
        assert_eq!(received.len(), expected_total);

        let mut idx = 0usize;
        for (tag, base_ts) in [("std", 10_000u64), ("frag", 20_000u64)] {
            for i in 0..ITERATIONS {
                let expected_text = make_payload(tag, i);
                match &received[idx] {
                    ControlMessage::ClipboardPush { text } => {
                        assert_eq!(
                            text.len(),
                            expected_text.len(),
                            "clipboard length mismatch at {tag} iter {i}"
                        );
                        assert_eq!(
                            text.as_str(),
                            expected_text.as_str(),
                            "clipboard payload mismatch at {tag} iter {i}"
                        );
                    }
                    other => panic!("expected ClipboardPush at {tag} iter {i}, got {other:?}"),
                }
                idx += 1;
                match &received[idx] {
                    ControlMessage::Ping { ts_us } => {
                        assert_eq!(
                            *ts_us,
                            base_ts + i as u64,
                            "ping ts_us mismatch at {tag} iter {i}"
                        );
                    }
                    other => panic!("expected Ping at {tag} iter {i}, got {other:?}"),
                }
                idx += 1;
            }
        }

        client.close();
        srv_task.await.unwrap();
    }

    #[tokio::test]
    async fn send_video_state_fences_gop_zero_and_throttles_idr_once_per_gop() {
        let mut state = SendVideoState::default();
        let t0 = Instant::now();
        let rtt = Duration::from_millis(20);
        let make = |gop_id: u32, frame_id: u32, flags: u8| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: frame_id as u64 * 8_333,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags,
        };

        // First GOP starting at gop_id = 0 MUST initialize active_gop = Some(0)
        assert!(
            !state
                .prepare_frame(&make(0, 0, VIDEO_FLAG_KEYFRAME), t0, rtt)
                .expect("gop 0 IDR must be accepted")
                .1
        );
        assert_eq!(state.active_gop, Some(0));

        let stalled_task = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        let stalled_abort = stalled_task.abort_handle();
        state.in_flight.push(InFlightStream {
            gop_id: 0,
            is_keyframe: false,
            is_disposable: false,
            payload_bytes: 16 * 1024,
            started_at: t0,
            abort_handle: stalled_abort.clone(),
        });

        // After REF_FRAME_STALL_MS on gop_id = 0, MUST emit needs_idr exactly ONCE
        let t_stalled = t0 + Duration::from_millis(REF_FRAME_STALL_MS + 10);
        assert!(
            state
                .prepare_frame(&make(0, 1, 0), t_stalled, rtt)
                .expect("gop 0 P-frame must be accepted")
                .1,
            "gop_id == 0 reference stall MUST trigger needs_idr"
        );
        assert!(
            !state
                .prepare_frame(&make(0, 2, 0), t_stalled + Duration::from_millis(10), rtt)
                .expect("second gop 0 P-frame must be accepted")
                .1,
            "second stalled check in the same GOP MUST NOT storm IDR requests"
        );

        // New IDR with gop_id = 1 aborts obsolete gop 0 stream and re-arms IDR signaling
        assert!(
            !state
                .prepare_frame(
                    &make(1, 3, VIDEO_FLAG_KEYFRAME),
                    t_stalled + Duration::from_millis(20),
                    rtt,
                )
                .expect("gop 1 IDR must be accepted")
                .1
        );
        assert_eq!(state.active_gop, Some(1));
        assert!(state.in_flight.is_empty());
        let _ = stalled_task.await;
    }

    #[tokio::test]
    async fn direct_quic_loopback_respects_rfc9000_1200b_floor_without_pmtud_expansion() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let host = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let relay = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let via = relay.local_addr().unwrap();
        let (size_tx, mut size_rx) = tokio::sync::mpsc::unbounded_channel::<usize>();
        let forward = tokio::spawn(async move {
            let mut buf = [0u8; 65536];
            let mut client_addr = None;
            loop {
                let Ok((n, src)) = relay.recv_from(&mut buf).await else {
                    break;
                };
                let dst = if src == host {
                    match client_addr {
                        Some(addr) => addr,
                        None => continue,
                    }
                } else {
                    client_addr.get_or_insert(src);
                    host
                };
                let _ = size_tx.send(n);
                let _ = relay.send_to(&buf[..n], dst).await;
            }
        });

        let payload_len = 96 * 1024;
        let srv_task = tokio::spawn(async move {
            let s = server.accept().await.unwrap();
            let _ = s.recv_control().await.unwrap();
            s.send_video_frame(
                VideoFrameHeader {
                    gop_id: 1,
                    frame_id: 1,
                    pts_us: 1000,
                    width: 1280,
                    height: 720,
                    codec: VideoCodec::Hevc,
                    flags: VIDEO_FLAG_KEYFRAME,
                },
                Bytes::from(vec![0x5Au8; payload_len]),
            )
            .await
            .unwrap();
            (server, s)
        });

        let (client, _, _) = connect_race(&[via], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 77 })
            .await
            .unwrap();
        match tokio::time::timeout(Duration::from_secs(3), client.recv_media())
            .await
            .unwrap()
            .unwrap()
        {
            ReceivedMedia::Video { payload, .. } => assert_eq!(payload.len(), payload_len),
            other => panic!("expected video frame, got {other:?}"),
        }

        let (server, _srv_sess) = srv_task.await.unwrap();
        let mut max_udp = 0usize;
        let mut count = 0usize;
        while let Ok(sz) = size_rx.try_recv() {
            max_udp = max_udp.max(sz);
            count += 1;
        }
        assert!(count > 50, "expected multi-packet video transfer");
        assert_eq!(
            max_udp,
            usize::from(QUIC_RFC9000_MIN_UDP_PAYLOAD),
            "PMTUD-disabled QUIC must stay pinned at the RFC 9000 1200B floor without expanding"
        );
        forward.abort();
        client.close();
        server.close();
    }

    #[tokio::test]
    async fn gamepad_fast_input_steady_analog_datagram_and_reliable_button_edge_roundtrip() {
        use vela_protocol::{GAMEPAD_BTN_EAST, GAMEPAD_BTN_SOUTH, GamepadState};

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let (ack_tx, mut ack_rx) = mpsc::channel::<GamepadState>(16);
        let server_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept session");
            let _ = session.recv_control().await.expect("recv ping");
            for _ in 0..7 {
                let pkt = tokio::time::timeout(Duration::from_secs(3), session.recv_fast_input())
                    .await
                    .expect("gamepad fast input timeout")
                    .expect("recv gamepad fast input");
                assert_eq!(pkt.op_kind().unwrap(), FastInputOp::GamepadState);
                let state = GamepadState::from_fast_packet(&pkt).expect("decode gamepad state");
                ack_tx.send(state).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("client connect");
        client
            .send_control(&ControlMessage::Ping { ts_us: 101 })
            .await
            .unwrap();
        assert!(
            client
                .conn
                .max_datagram_size()
                .is_some_and(|m| m >= FastInputDatagram::WIRE_LEN),
            "test session must negotiate QUIC datagrams"
        );

        let dgram_seq = || {
            *client
                .fast_input_dgram_seq
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        let base_seq = dgram_seq();

        // 1. First packet for slot 0 -> reliable uni-stream (no prior button baseline)
        let s1 = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH,
            lx: 0.25,
            ly: 0.5,
            rx: 0.0,
            ry: 0.0,
            lt: 10,
            rt: 200,
        };
        client
            .send_fast_input(s1.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq,
            "initial slot state must use reliable stream"
        );
        assert_eq!(ack_rx.recv().await.unwrap(), s1);

        // 2. Steady analog update on slot 0 (same buttons, reliable_edge=false) -> datagram
        let s2 = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH,
            lx: 0.75,
            ly: -0.5,
            rx: 0.125,
            ry: 0.25,
            lt: 30,
            rt: 240,
        };
        client
            .send_fast_input(s2.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 1,
            "steady-button analog motion must use unreliable FastInputDatagram"
        );
        assert_eq!(ack_rx.recv().await.unwrap(), s2);

        // 3. First packet for slot 1 -> reliable uni-stream (independent per-slot cache)
        let s3 = GamepadState {
            slot: 1,
            buttons: 0,
            lx: -0.5,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 0,
        };
        client
            .send_fast_input(s3.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 1,
            "first packet on slot 1 must use reliable stream"
        );
        assert_eq!(ack_rx.recv().await.unwrap(), s3);

        // 4. Steady analog update on slot 1 -> datagram (slot 0 cache unaffected)
        let s4 = GamepadState {
            slot: 1,
            buttons: 0,
            lx: -0.75,
            ly: 0.25,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 64,
        };
        client
            .send_fast_input(s4.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 2,
            "steady-button analog update on slot 1 must use datagram"
        );
        assert_eq!(ack_rx.recv().await.unwrap(), s4);

        // 5. Button mask edge on slot 0 without GAMEPAD_FLAG_RELIABLE_EDGE -> reliable stream
        let s5 = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH | GAMEPAD_BTN_EAST,
            lx: 0.75,
            ly: -0.5,
            rx: 0.125,
            ry: 0.25,
            lt: 30,
            rt: 240,
        };
        client
            .send_fast_input(s5.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 2,
            "button bitmask change must force reliable 0x05 uni-stream"
        );
        assert_eq!(ack_rx.recv().await.unwrap(), s5);

        // 6. Explicit GAMEPAD_FLAG_RELIABLE_EDGE with unchanged buttons -> reliable stream
        let s6 = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH | GAMEPAD_BTN_EAST,
            lx: 0.0,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 0,
        };
        client
            .send_fast_input(s6.to_fast_packet(true))
            .await
            .unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 2,
            "GAMEPAD_FLAG_RELIABLE_EDGE must force reliable 0x05 uni-stream"
        );
        assert_eq!(ack_rx.recv().await.unwrap(), s6);

        // 7. Full neutral release with GAMEPAD_FLAG_RELIABLE_EDGE -> reliable stream
        let s7 = GamepadState {
            slot: 0,
            buttons: 0,
            lx: 0.0,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 0,
        };
        client
            .send_fast_input(s7.to_fast_packet(true))
            .await
            .unwrap();
        assert_eq!(dgram_seq(), base_seq + 2);
        assert_eq!(ack_rx.recv().await.unwrap(), s7);

        client.close();
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn gamepad_analog_return_to_zero_auto_promotes_to_reliable_and_drops_stale_late_datagram()
    {
        use vela_protocol::GamepadState;

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let (ack_tx, mut ack_rx) = mpsc::channel::<GamepadState>(16);
        let server_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept session");
            let _ = session.recv_control().await.expect("recv ping");
            // Expect exactly 5 valid states (s1, s2, s3, s4, s5); the delayed stale s2 datagram
            // arriving between s4 and s5 MUST be dropped by generation fencing.
            for _ in 0..5 {
                let pkt = tokio::time::timeout(Duration::from_secs(3), session.recv_fast_input())
                    .await
                    .expect("gamepad fast input timeout")
                    .expect("recv gamepad fast input");
                assert_eq!(
                    pkt.flags & GAMEPAD_FLAG_GEN_MASK,
                    0,
                    "transport generation bits must be stripped before returning to callers"
                );
                let state = GamepadState::from_fast_packet(&pkt).expect("decode gamepad state");
                ack_tx.send(state).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("client connect");
        client
            .send_control(&ControlMessage::Ping { ts_us: 103 })
            .await
            .unwrap();
        assert!(
            client
                .conn
                .max_datagram_size()
                .is_some_and(|m| m >= FastInputDatagram::WIRE_LEN),
            "test session must negotiate QUIC datagrams"
        );

        let dgram_seq = || {
            *client
                .fast_input_dgram_seq
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        let base_seq = dgram_seq();

        // 1. Initial non-zero deflection on slot 0 -> reliable stream (gen=1)
        let s1 = GamepadState {
            slot: 0,
            buttons: 0,
            lx: 0.8,
            ly: 0.6,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 200,
        };
        client
            .send_fast_input(s1.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(dgram_seq(), base_seq);
        assert_eq!(ack_rx.recv().await.unwrap(), s1);

        // 2. Steady non-zero drag -> unreliable datagram (gen=1, dgram_seq + 1)
        let s2 = GamepadState {
            slot: 0,
            buttons: 0,
            lx: 0.9,
            ly: 0.5,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 200,
        };
        client
            .send_fast_input(s2.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(dgram_seq(), base_seq + 1);
        assert_eq!(ack_rx.recv().await.unwrap(), s2);

        // 3. Left stick releases to (0, 0) while RT is still held AND reliable_edge=false ->
        //    transport MUST auto-promote to reliable 0x05 uni-stream and bump gen (1 -> 2).
        let s3 = GamepadState {
            slot: 0,
            buttons: 0,
            lx: 0.0,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 200,
        };
        client
            .send_fast_input(s3.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 1,
            "stick return-to-zero must auto-promote to reliable 0x05 uni-stream"
        );
        assert_eq!(ack_rx.recv().await.unwrap(), s3);

        // 4. RT trigger releases to 0 with reliable_edge=false -> MUST also auto-promote (gen 2 -> 3).
        let s4 = GamepadState {
            slot: 0,
            buttons: 0,
            lx: 0.0,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 0,
        };
        client
            .send_fast_input(s4.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 1,
            "trigger return-to-zero must auto-promote to reliable 0x05 uni-stream"
        );
        assert_eq!(ack_rx.recv().await.unwrap(), s4);

        // 5. Inject a delayed cellular unreliable 0x15 datagram from stale gen=1 (`lx=0.9, ly=0.5`)
        //    with a fresh datagram sequence number AFTER the reliable neutral release (`gen=3`).
        let mut stale_pkt = s2.to_fast_packet(false);
        stale_pkt.flags |= encode_gamepad_gen(1);
        let stale_seq = {
            let mut seq_guard = client
                .fast_input_dgram_seq
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let seq = *seq_guard;
            *seq_guard = seq.wrapping_add(1);
            seq
        };
        let stale_dg = FastInputDatagram {
            seq: stale_seq,
            packet: stale_pkt,
        };
        let mut wire = [0u8; FastInputDatagram::WIRE_LEN];
        stale_dg.encode(&mut wire);
        client
            .conn
            .send_datagram(Bytes::copy_from_slice(&wire))
            .expect("send simulated delayed cellular datagram");

        // Give the delayed datagram a brief window to arrive before sending the next real drag.
        tokio::time::sleep(Duration::from_millis(25)).await;

        // 6. Send a new valid post-release drag (`gen=3`) -> MUST be delivered immediately and
        //    must be the very next state received (proving the delayed stale datagram was dropped).
        let s5 = GamepadState {
            slot: 0,
            buttons: 0,
            lx: -0.4,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 0,
        };
        client
            .send_fast_input(s5.to_fast_packet(false))
            .await
            .unwrap();
        assert_eq!(
            ack_rx.recv().await.unwrap(),
            s5,
            "delayed out-of-order non-zero datagram from prior generation must be dropped and never overwrite neutral release"
        );

        client.close();
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn pointer_delta_uses_reliable_uni_stream_while_pointer_move_uses_datagram() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let (ack_tx, mut ack_rx) = mpsc::channel::<FastInputPacket>(8);
        let server_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept session");
            let _ = session.recv_control().await.expect("recv ping");
            for _ in 0..3 {
                let pkt = tokio::time::timeout(Duration::from_secs(3), session.recv_fast_input())
                    .await
                    .expect("pointer fast input timeout")
                    .expect("recv pointer fast input");
                ack_tx.send(pkt).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("client connect");
        client
            .send_control(&ControlMessage::Ping { ts_us: 102 })
            .await
            .unwrap();
        assert!(
            client
                .conn
                .max_datagram_size()
                .is_some_and(|m| m >= FastInputDatagram::WIRE_LEN),
            "test session must negotiate QUIC datagrams"
        );

        let dgram_seq = || {
            *client
                .fast_input_dgram_seq
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        let base_seq = dgram_seq();

        // 1. Cumulative relative PointerDelta must stay on reliable 0x05 uni-stream
        let delta_a = FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: 0,
            aux: 0,
            f0: 12.5,
            f1: -8.25,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        client.send_fast_input(delta_a).await.unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq,
            "cumulative PointerDelta must not use unreliable FastInputDatagram"
        );
        let rx_a = ack_rx.recv().await.unwrap();
        assert_eq!(rx_a.op_kind().unwrap(), FastInputOp::PointerDelta);
        assert_eq!(rx_a.f0, 12.5);
        assert_eq!(rx_a.f1, -8.25);

        // 2. Subsequent PointerDelta also stays ordered & reliable
        let delta_b = FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: 0,
            aux: 0,
            f0: -3.5,
            f1: 19.0,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        client.send_fast_input(delta_b).await.unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq,
            "every cumulative PointerDelta must stay on reliable 0x05 uni-stream"
        );
        let rx_b = ack_rx.recv().await.unwrap();
        assert_eq!(rx_b.op_kind().unwrap(), FastInputOp::PointerDelta);
        assert_eq!(rx_b.f0, -3.5);
        assert_eq!(rx_b.f1, 19.0);

        // 3. Idempotent absolute PointerMove still uses unreliable FastInputDatagram
        let abs_move = FastInputPacket {
            op: FastInputOp::PointerMove as u8,
            flags: 0,
            aux: 0,
            f0: 0.42,
            f1: 0.68,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        client.send_fast_input(abs_move).await.unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 1,
            "idempotent absolute PointerMove should keep using FastInputDatagram"
        );
        let rx_c = ack_rx.recv().await.unwrap();
        assert_eq!(rx_c.op_kind().unwrap(), FastInputOp::PointerMove);
        assert_eq!(rx_c.f0, 0.42);
        assert_eq!(rx_c.f1, 0.68);

        client.close();
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn cumulative_pointer_delta_uses_datagram_and_recovers_10pct_loss_and_reorder() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let (ack_tx, mut ack_rx) = mpsc::channel::<FastInputPacket>(64);
        let server_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept session");
            let _ = session.recv_control().await.expect("initial ping");
            while let Ok(pkt) = session.recv_fast_input().await {
                let _ = ack_tx.send(pkt).await;
            }
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("client connect");
        client
            .send_control(&ControlMessage::Ping { ts_us: 103 })
            .await
            .unwrap();
        let dgram_seq = || {
            *client
                .fast_input_dgram_seq
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        let base_seq = dgram_seq();

        // 1. Cumulative PointerDelta routes over zero-HOL QUIC datagram 0x15!
        let mut cum_x = 0.0f64;
        let mut cum_y = 0.0f64;
        let mut expected_total_x = 0.0f64;
        let mut expected_total_y = 0.0f64;
        let mut wire_packets = Vec::new();
        for i in 1..=20u16 {
            let dx = (i as f32) * 1.5 - 5.0;
            let dy = -(i as f32) * 0.75 + 2.0;
            cum_x += f64::from(dx);
            cum_y += f64::from(dy);
            expected_total_x += f64::from(dx);
            expected_total_y += f64::from(dy);
            wire_packets.push(FastInputPacket {
                op: FastInputOp::PointerDelta as u8,
                flags: POINTER_DELTA_FLAG_CUMULATIVE
                    | vela_protocol::POINTER_DELTA_FLAG_RAW_RELATIVE,
                aux: i,
                f0: dx,
                f1: dy,
                f2: cum_x as f32,
                f3: cum_y as f32,
                f4: 0.0,
            });
        }

        client.send_fast_input(wire_packets[0]).await.unwrap();
        assert_eq!(
            dgram_seq(),
            base_seq + 1,
            "cumulative PointerDelta must route over unreliable FastInputDatagram 0x15"
        );
        // Simulate >10% packet loss + out-of-order delivery across remaining packets.
        let mut delivered_indices = vec![2usize, 3, 5, 4, 7, 8, 10, 12, 11, 14, 16, 17, 19];
        for &idx in &delivered_indices {
            client.send_fast_input(wire_packets[idx]).await.unwrap();
        }
        assert_eq!(dgram_seq(), base_seq + 1 + delivered_indices.len() as u32);

        // Server receives monotonic packets whose resolved (f0, f1) AND PointerDeltaCumTracker
        // sums both equal exact 100% net displacement despite dropped + reordered packets!
        let mut rx_sum_x = 0.0f64;
        let mut rx_sum_y = 0.0f64;
        let mut peer_tracker = PointerDeltaCumTracker::new();
        let mut peer_sum_x = 0.0f64;
        let mut peer_sum_y = 0.0f64;
        delivered_indices.retain(|&idx| idx != 4 && idx != 11);
        let expected_rx_count = 1 + delivered_indices.len();
        for _ in 0..expected_rx_count {
            let pkt = tokio::time::timeout(Duration::from_secs(2), ack_rx.recv())
                .await
                .expect("receive cumulative PointerDelta")
                .expect("channel open");
            assert_eq!(
                pkt.flags,
                POINTER_DELTA_FLAG_CUMULATIVE | vela_protocol::POINTER_DELTA_FLAG_RAW_RELATIVE
            );
            rx_sum_x += f64::from(pkt.f0);
            rx_sum_y += f64::from(pkt.f1);
            let (pdx, pdy) = peer_tracker
                .resolve(&pkt)
                .expect("downstream tracker must stay idempotent");
            assert!((pdx - pkt.f0).abs() < 1e-4);
            assert!((pdy - pkt.f1).abs() < 1e-4);
            peer_sum_x += f64::from(pdx);
            peer_sum_y += f64::from(pdy);
        }
        assert!(
            (rx_sum_x - expected_total_x).abs() < 1e-3
                && (rx_sum_y - expected_total_y).abs() < 1e-3,
            "net displacement must recover 100% across drops+reorder: got ({rx_sum_x}, {rx_sum_y}), expected ({expected_total_x}, {expected_total_y})"
        );
        assert!(
            (peer_sum_x - expected_total_x).abs() < 1e-3
                && (peer_sum_y - expected_total_y).abs() < 1e-3
        );

        client.close();
        server_task.await.unwrap();
    }

    #[test]
    fn path_identity_ignores_same_ip_udp_port_rebind_and_detects_ip_switch() {
        let rtt = Some(Duration::from_millis(36));

        // Direct UDP CGNAT port churn (`:58577` -> `:58578` on same IPv4 or IPv4-mapped IPv6)
        let d1 = path_identity_for_direct_socket("203.0.113.42:58577".parse().unwrap(), rtt);
        let d2 = path_identity_for_direct_socket("203.0.113.42:58578".parse().unwrap(), rtt);
        let d3 =
            path_identity_for_direct_socket("[::ffff:203.0.113.42]:61234".parse().unwrap(), rtt);
        assert!(!d2.is_path_switch_from(d1));
        assert!(!d3.is_path_switch_from(d1));

        // Genuine IP change (e.g. Wi-Fi <-> 5G cell handoff) MUST still be detected as path switch.
        let d_other_ip =
            path_identity_for_direct_socket("198.51.100.7:58577".parse().unwrap(), rtt);
        assert!(d_other_ip.is_path_switch_from(d1));

        // P2P direct IP CGNAT port churn (`:40111` -> `:40999`) MUST NOT reset GCC/pacer/IDR.
        let p1 = path_identity_for_p2p_ip("203.0.113.42:40111".parse().unwrap(), false);
        let p2 = path_identity_for_p2p_ip("203.0.113.42:40999".parse().unwrap(), false);
        let p_other = path_identity_for_p2p_ip("198.51.100.7:40111".parse().unwrap(), false);
        assert!(!p2.is_path_switch_from(p1));
        assert!(p_other.is_path_switch_from(p1));
    }

    #[test]
    fn measured_rtt_direct_path_classification_promotes_local_tailscale_and_demotes_wan_rfc1918() {
        // Local Tailscale CGNAT (`100.64.0.0/10`) with measured RTT < 10ms MUST classify as
        // LanDirect so LAN-grade policy (35 Mbps startup) applies without false WAN throttling.
        let ts_lan = path_identity_for_direct_socket(
            "100.97.36.39:47890".parse().unwrap(),
            Some(Duration::from_millis(3)),
        );
        assert_eq!(ts_lan.kind, TransportPathKind::LanDirect);
        let ts_policy = initial_video_policy(
            ts_lan.kind,
            Some(Duration::from_millis(3)),
            InitialVideoCapabilities::default(),
        );
        assert_eq!(ts_policy.path_kind, TransportPathKind::LanDirect);
        assert_eq!(ts_policy.initial_bitrate_kbps, STARTUP_LAN_KBPS);

        // Tailscale CGNAT with >= 10ms RTT (or unmeasured RTT) stays WanDirect.
        let ts_wan = path_identity_for_direct_socket(
            "100.97.36.39:47890".parse().unwrap(),
            Some(Duration::from_millis(30)),
        );
        assert_eq!(ts_wan.kind, TransportPathKind::WanDirect);
        let ts_none = path_identity_for_direct_socket("100.97.36.39:47890".parse().unwrap(), None);
        assert_eq!(ts_none.kind, TransportPathKind::WanDirect);

        // RFC 1918 with < 15ms RTT is LanDirect; RFC 1918 with >= 15ms RTT stays WanDirect.
        let rfc1918_lan = path_identity_for_direct_socket(
            "192.168.1.42:47890".parse().unwrap(),
            Some(Duration::from_millis(4)),
        );
        assert_eq!(rfc1918_lan.kind, TransportPathKind::LanDirect);
        let rfc1918_wan = path_identity_for_direct_socket(
            "192.168.1.42:47890".parse().unwrap(),
            Some(Duration::from_millis(15)),
        );
        assert_eq!(rfc1918_wan.kind, TransportPathKind::WanDirect);
    }

    #[test]
    fn path_switch_hysteresis_absorbs_same_ip_wifi_jitter_and_triggers_sustained_roam_or_ip_change()
    {
        let mut hyst = PathSwitchHysteresis::default();
        let lan_addr: SocketAddr = "192.168.1.42:47890".parse().unwrap();
        let ts_addr: SocketAddr = "100.97.36.39:47890".parse().unwrap();
        let other_addr: SocketAddr = "198.51.100.7:47890".parse().unwrap();

        // 1. Same RFC 1918 IP spiking 1ms -> 14..25ms Wi-Fi jitter produces ZERO roam resets!
        let prev_lan = path_identity_for_direct_socket(lan_addr, Some(Duration::from_millis(1)));
        assert_eq!(prev_lan.kind, TransportPathKind::LanDirect);
        for ms in [14u64, 15, 16, 18, 22, 25, 29, 16, 15, 20] {
            let rtt = Some(Duration::from_millis(ms));
            let cur = path_identity_for_direct_socket(lan_addr, rtt);
            assert!(cur.is_same_endpoint_as(prev_lan));
            assert!(
                !hyst.evaluate(prev_lan, cur, rtt),
                "same-IP {ms}ms Wi-Fi jitter must never trigger fake LanDirect -> WanDirect roam"
            );
        }

        // 2. Same Tailscale IP spiking 3ms -> 14–16ms Wi-Fi jitter produces ZERO roam resets!
        let prev_ts_lan = path_identity_for_direct_socket(ts_addr, Some(Duration::from_millis(3)));
        assert_eq!(prev_ts_lan.kind, TransportPathKind::LanDirect);
        for ms in [10u64, 14, 16, 20, 28, 12] {
            let rtt = Some(Duration::from_millis(ms));
            let cur = path_identity_for_direct_socket(ts_addr, rtt);
            assert!(
                !hyst.evaluate(prev_ts_lan, cur, rtt),
                "same-IP Tailscale {ms}ms jitter must never trigger fake roam reset"
            );
        }

        // 3. Interrupted high-RTT burst (< 8 consecutive >= 30ms polls) resets streak immediately!
        for _ in 0..(SAME_ENDPOINT_WAN_DEMOTE_POLLS - 1) {
            let rtt = Some(Duration::from_millis(55));
            let cur = path_identity_for_direct_socket(ts_addr, rtt);
            assert!(!hyst.evaluate(prev_ts_lan, cur, rtt));
        }
        // Single < 30ms sample clears streak so next poll starts from 1 again.
        let brief_drop_rtt = Some(Duration::from_millis(24));
        let brief_drop_cur = path_identity_for_direct_socket(ts_addr, brief_drop_rtt);
        assert!(!hyst.evaluate(prev_ts_lan, brief_drop_cur, brief_drop_rtt));

        // 4. Genuine Tailscale LAN -> 5G roam: >= 8 consecutive polls at 55ms triggers cleanly on poll #8!
        let mut fired_on_poll = None;
        for poll in 1..=SAME_ENDPOINT_WAN_DEMOTE_POLLS {
            let rtt = Some(Duration::from_millis(55));
            let cur = path_identity_for_direct_socket(ts_addr, rtt);
            if hyst.evaluate(prev_ts_lan, cur, rtt) {
                fired_on_poll = Some(poll);
            }
        }
        assert_eq!(fired_on_poll, Some(SAME_ENDPOINT_WAN_DEMOTE_POLLS));

        // 5. Same-endpoint WanDirect -> LanDirect requires 2 consecutive low-RTT polls (no ping-pong).
        let prev_ts_wan = path_identity_for_direct_socket(ts_addr, Some(Duration::from_millis(55)));
        let cur_low = path_identity_for_direct_socket(ts_addr, Some(Duration::from_millis(4)));
        assert!(!hyst.evaluate(prev_ts_wan, cur_low, Some(Duration::from_millis(4))));
        // Ping-pong back to WanDirect clears promotion streak.
        assert!(!hyst.evaluate(prev_ts_wan, prev_ts_wan, Some(Duration::from_millis(40))));
        // Two consecutive low-RTT polls promote cleanly.
        assert!(!hyst.evaluate(prev_ts_wan, cur_low, Some(Duration::from_millis(4))));
        assert!(hyst.evaluate(prev_ts_wan, cur_low, Some(Duration::from_millis(4))));

        // 6. True endpoint switches (different IP, Relay <-> Direct, USB <-> LAN, Unknown -> *)
        //    MUST trigger immediately with 0 delay!
        let other_ip_wan =
            path_identity_for_direct_socket(other_addr, Some(Duration::from_millis(20)));
        assert!(!other_ip_wan.is_same_endpoint_as(prev_lan));
        assert!(hyst.evaluate(prev_lan, other_ip_wan, Some(Duration::from_millis(20))));
        let unknown_same_ip = PathIdentity {
            kind: TransportPathKind::Unknown,
            ..prev_lan
        };
        assert!(hyst.evaluate(unknown_same_ip, prev_lan, Some(Duration::from_millis(2))));
    }

    #[tokio::test]
    async fn usb_priority_prefer_usb_picks_wired_over_live_lan_listener() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let lan_addr = server.local_addr().unwrap();
        let bridge_port = server.usb_bridge_port().expect("ephemeral usb bridge");
        let fp = server.fingerprint_hex();

        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.expect("accept usb session");
            let ping = sess.recv_control().await.expect("recv ping");
            assert!(matches!(ping, ControlMessage::Ping { ts_us: 7001 }));
            sess.send_control(&ControlMessage::Pong {
                ts_us: 7001,
                rtt_us: 100,
                fps: 120,
                bitrate_kbps: 40_000,
            })
            .await
            .expect("send pong");
            tokio::time::sleep(Duration::from_millis(30)).await;
            server.close();
        });

        let (client, label, observed_fp) = connect_race_with_options(
            &[lan_addr],
            Some(&fp),
            None,
            false,
            None,
            Some(bridge_port),
            UsbTransportPriority::PreferUsb,
            Duration::from_secs(3),
        )
        .await
        .expect("PreferUsb must connect over active USB bridge");
        assert_eq!(label, "usb:wired");
        assert_eq!(observed_fp, fp);
        assert!(client.is_via_usb_bridge());

        client
            .send_control(&ControlMessage::Ping { ts_us: 7001 })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::Pong { ts_us: 7001, .. }
        ));
        client.close();
        srv_task.await.unwrap();
    }

    #[tokio::test]
    async fn usb_priority_prefer_usb_wakes_lan_immediately_on_econnrefused() {
        // Warm up TLS crypto provider and client identity so cold keygen doesn't skew latency.
        tls::install_crypto_provider();
        let _ = default_client_identity();

        // Reserve and immediately release an ephemeral localhost TCP port so it returns ECONNREFUSED.
        let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_usb_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let lan_addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.expect("accept lan session");
            let ping = sess.recv_control().await.expect("recv ping");
            assert!(matches!(ping, ControlMessage::Ping { ts_us: 7002 }));
            sess.send_control(&ControlMessage::Pong {
                ts_us: 7002,
                rtt_us: 100,
                fps: 120,
                bitrate_kbps: 40_000,
            })
            .await
            .expect("send pong");
            tokio::time::sleep(Duration::from_millis(20)).await;
            server.close();
        });

        let started = Instant::now();
        let (client, label, observed_fp) = connect_race_with_options(
            &[lan_addr],
            Some(&fp),
            None,
            false,
            None,
            Some(closed_usb_port),
            UsbTransportPriority::PreferUsb,
            Duration::from_secs(3),
        )
        .await
        .expect("PreferUsb must fall back immediately to LAN when USB port is refused");
        let elapsed = started.elapsed();

        assert_eq!(label, lan_addr.to_string());
        assert_eq!(observed_fp, fp);
        assert!(
            elapsed < Duration::from_millis(50),
            "PreferUsb must wake LAN immediately on ECONNREFUSED (<50ms, not waiting 60ms), took {elapsed:?}"
        );

        client
            .send_control(&ControlMessage::Ping { ts_us: 7002 })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::Pong { ts_us: 7002, .. }
        ));
        client.close();
        srv_task.await.unwrap();
    }

    #[tokio::test]
    async fn usb_priority_prefer_lan_lets_lan_win_over_usb_bridge() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let lan_addr = server.local_addr().unwrap();
        let bridge_port = server.usb_bridge_port().expect("ephemeral usb bridge");
        let fp = server.fingerprint_hex();

        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.expect("accept lan session");
            let ping = sess.recv_control().await.expect("recv ping");
            assert!(matches!(ping, ControlMessage::Ping { ts_us: 7003 }));
            sess.send_control(&ControlMessage::Pong {
                ts_us: 7003,
                rtt_us: 100,
                fps: 120,
                bitrate_kbps: 40_000,
            })
            .await
            .expect("send pong");
            tokio::time::sleep(Duration::from_millis(30)).await;
            server.close();
        });

        let (client, label, observed_fp) = connect_race_with_options(
            &[lan_addr],
            Some(&fp),
            None,
            false,
            None,
            Some(bridge_port),
            UsbTransportPriority::PreferLan,
            Duration::from_secs(3),
        )
        .await
        .expect("PreferLan must connect over LAN");
        assert_eq!(label, lan_addr.to_string());
        assert_eq!(observed_fp, fp);

        client
            .send_control(&ControlMessage::Ping { ts_us: 7003 })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::Pong { ts_us: 7003, .. }
        ));
        client.close();
        srv_task.await.unwrap();
    }

    #[tokio::test]
    async fn usb_priority_usb_only_dials_usb_and_never_touches_live_lan_when_closed() {
        // 1. Active USB bridge -> connects over "usb:wired".
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let lan_addr = server.local_addr().unwrap();
        let bridge_port = server.usb_bridge_port().expect("ephemeral usb bridge");
        let fp = server.fingerprint_hex();

        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.expect("accept usb-only session");
            let ping = sess.recv_control().await.expect("recv ping");
            assert!(matches!(ping, ControlMessage::Ping { ts_us: 7004 }));
            sess.send_control(&ControlMessage::Pong {
                ts_us: 7004,
                rtt_us: 100,
                fps: 120,
                bitrate_kbps: 40_000,
            })
            .await
            .expect("send pong");
            tokio::time::sleep(Duration::from_millis(30)).await;
            server.close();
        });

        let (client, label, observed_fp) = connect_race_with_options(
            &[lan_addr],
            Some(&fp),
            None,
            false,
            None,
            Some(bridge_port),
            UsbTransportPriority::UsbOnly,
            Duration::from_secs(3),
        )
        .await
        .expect("UsbOnly must connect when USB bridge is active");
        assert_eq!(label, "usb:wired");
        assert_eq!(observed_fp, fp);
        assert!(client.is_via_usb_bridge());
        client
            .send_control(&ControlMessage::Ping { ts_us: 7004 })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::Pong { ts_us: 7004, .. }
        ));
        client.close();
        srv_task.await.unwrap();

        // 2. Closed USB bridge -> MUST fail cleanly with "usb-only: ..." WITHOUT touching a live LAN listener.
        let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_usb_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);

        let live_server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let live_lan_addr = live_server.local_addr().unwrap();
        let live_fp = live_server.fingerprint_hex();
        let udp_sentinel = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let sentinel_addr = udp_sentinel.local_addr().unwrap();

        let err = match connect_race_with_options(
            &[sentinel_addr, live_lan_addr],
            Some(&live_fp),
            None,
            false,
            None,
            Some(closed_usb_port),
            UsbTransportPriority::UsbOnly,
            Duration::from_secs(3),
        )
        .await
        {
            Ok((_, label, _)) => panic!(
                "UsbOnly must fail when USB bridge is closed even with live LAN listeners, got {label}"
            ),
            Err(e) => e,
        };
        match err {
            TransportError::AllEndpointsFailed(msg) => {
                assert!(
                    msg.starts_with("usb-only:"),
                    "expected descriptive usb-only error, got: {msg}"
                );
            }
            other => panic!("expected TransportError::AllEndpointsFailed, got {other:?}"),
        }

        // Verify zero packets hit the live UDP LAN sentinel.
        let mut buf = [0u8; 64];
        assert!(
            udp_sentinel.try_recv(&mut buf).is_err(),
            "UsbOnly MUST NEVER send UDP packets to LAN candidates"
        );

        // 3. Unconfigured USB bridge port -> clean usb-only error.
        let missing_port_err = match connect_race_with_options(
            &[live_lan_addr],
            Some(&live_fp),
            None,
            false,
            None,
            None,
            UsbTransportPriority::UsbOnly,
            Duration::from_secs(3),
        )
        .await
        {
            Ok((_, label, _)) => {
                panic!("UsbOnly with None usb_bridge_port must fail, got {label}")
            }
            Err(e) => e,
        };
        match missing_port_err {
            TransportError::AllEndpointsFailed(msg) => {
                assert!(msg.starts_with("usb-only:"), "got: {msg}");
            }
            other => panic!("expected TransportError::AllEndpointsFailed, got {other:?}"),
        }

        live_server.close();
    }

    #[tokio::test]
    async fn usb_priority_usb_only_fails_fast_on_tcp_eof_instead_of_handshake_timeout() {
        tls::install_crypto_provider();
        let _ = default_client_identity();

        // Test both immediate FIN/EOF (0ms, adb reverse with no PC listener) and mid-handshake
        // FIN/EOF (30ms, after QUIC Initial packets are in flight).
        for drop_delay_ms in [0u64, 30u64] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let eof_port = listener.local_addr().unwrap().port();
            let accept_and_drop = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                if drop_delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(drop_delay_ms)).await;
                }
                drop(tcp);
            });

            let started = Instant::now();
            let err = match connect_race_with_options(
                &[],
                None,
                None,
                false,
                None,
                Some(eof_port),
                UsbTransportPriority::UsbOnly,
                Duration::from_secs(5),
            )
            .await
            {
                Ok((_, label, _)) => {
                    panic!("UsbOnly against immediate-EOF TCP port must fail, got {label}")
                }
                Err(e) => e,
            };
            let elapsed = started.elapsed();

            assert!(
                elapsed < Duration::from_millis(500),
                "UsbOnly must fail fast on TCP EOF (drop_delay={drop_delay_ms}ms, timeout=5s), took {elapsed:?}"
            );
            match err {
                TransportError::AllEndpointsFailed(msg) => {
                    assert!(
                        msg.starts_with(&format!("usb-only: usb:{eof_port}:")),
                        "expected usb-only prefix, got: {msg}"
                    );
                    assert!(
                        msg.contains("EOF"),
                        "expected EOF error instead of handshake timeout, got: {msg}"
                    );
                    assert!(
                        !msg.contains("handshake timed out"),
                        "must NOT report misleading QUIC handshake timeout on TCP EOF: {msg}"
                    );
                }
                other => panic!("expected TransportError::AllEndpointsFailed, got {other:?}"),
            }
            accept_and_drop.await.unwrap();
        }
    }

    #[tokio::test]
    async fn usb_priority_prefer_usb_wakes_lan_immediately_on_tcp_eof() {
        tls::install_crypto_provider();
        let _ = default_client_identity();

        // 1. Live LAN server + accept-and-drop USB listener -> PreferUsb must wake LAN early on
        //    TCP EOF instead of waiting the full 60ms USB head start or 5s handshake timeout.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let eof_usb_port = listener.local_addr().unwrap().port();
        let accept_and_drop = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            drop(tcp);
        });

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let lan_addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.expect("accept lan fallback session");
            let ping = sess.recv_control().await.expect("recv ping");
            assert!(matches!(ping, ControlMessage::Ping { ts_us: 7005 }));
            sess.send_control(&ControlMessage::Pong {
                ts_us: 7005,
                rtt_us: 100,
                fps: 120,
                bitrate_kbps: 40_000,
            })
            .await
            .expect("send pong");
            tokio::time::sleep(Duration::from_millis(20)).await;
            server.close();
        });

        let started = Instant::now();
        let (client, label, observed_fp) = connect_race_with_options(
            &[lan_addr],
            Some(&fp),
            None,
            false,
            None,
            Some(eof_usb_port),
            UsbTransportPriority::PreferUsb,
            Duration::from_secs(5),
        )
        .await
        .expect("PreferUsb must fall back immediately to LAN when USB bridge sends immediate EOF");
        let elapsed = started.elapsed();

        assert_eq!(label, lan_addr.to_string());
        assert_eq!(observed_fp, fp);
        assert!(
            elapsed < Duration::from_millis(50),
            "PreferUsb must wake LAN immediately on USB TCP EOF (<50ms, not waiting 60ms/5s), took {elapsed:?}"
        );

        client
            .send_control(&ControlMessage::Ping { ts_us: 7005 })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::Pong { ts_us: 7005, .. }
        ));
        client.close();
        srv_task.await.unwrap();
        accept_and_drop.await.unwrap();

        // 2. No LAN candidates + accept-and-drop USB listener -> PreferUsb must fail fast (<500ms)
        //    with EOF instead of stalling for the full 5s connect_timeout.
        let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let eof_usb_port2 = listener2.local_addr().unwrap().port();
        let accept_and_drop2 = tokio::spawn(async move {
            let (tcp, _) = listener2.accept().await.unwrap();
            drop(tcp);
        });

        let started2 = Instant::now();
        let err = match connect_race_with_options(
            &[],
            None,
            None,
            false,
            None,
            Some(eof_usb_port2),
            UsbTransportPriority::PreferUsb,
            Duration::from_secs(5),
        )
        .await
        {
            Ok((_, label, _)) => panic!("expected EOF failure, got {label}"),
            Err(e) => e,
        };
        let elapsed2 = started2.elapsed();
        assert!(
            elapsed2 < Duration::from_millis(500),
            "PreferUsb with only EOF USB candidate must fail in <500ms (timeout=5s), took {elapsed2:?}"
        );
        match err {
            TransportError::AllEndpointsFailed(msg) => {
                assert!(msg.contains("EOF"), "expected EOF in error, got: {msg}");
                assert!(
                    !msg.contains("handshake timed out"),
                    "must NOT report handshake timeout: {msg}"
                );
            }
            other => panic!("expected TransportError::AllEndpointsFailed, got {other:?}"),
        }
        accept_and_drop2.await.unwrap();
    }

    #[test]
    fn p2p_server_close_from_non_tokio_thread_closes_iroh_endpoint_cleanly() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build test runtime");
        let server = rt
            .block_on(async {
                VelaServer::bind_with_p2p("127.0.0.1:0".parse().unwrap(), None, true, None).await
            })
            .expect("bind p2p server");
        let ep = server
            .p2p_endpoint
            .as_ref()
            .expect("p2p endpoint should be present")
            .clone();
        assert!(!ep.is_closed(), "endpoint should be open before close()");

        // Simulate Windows `shutdown_host_cleanly` / macOS `vela_server_stop` calling `close()`
        // from an external non-Tokio OS thread right before tearing down the runtime.
        let handle = std::thread::spawn(move || {
            server.close();
            server
        });
        let server = handle.join().expect("close thread panicked");
        assert!(
            ep.is_closed(),
            "VelaServer::close() from non-Tokio thread must close iroh::Endpoint cleanly"
        );
        drop(server);
        rt.shutdown_timeout(Duration::from_secs(2));
    }

    #[tokio::test]
    async fn send_video_state_high_rtt_150ms_and_240ms_p_frame_retransmit_no_false_idr_storm() {
        // Formula sanity across LAN, 5G, and intercontinental WAN RTTs:
        assert_eq!(
            compute_ref_frame_stall_budget_ms(Duration::from_millis(2)),
            200
        );
        assert_eq!(
            compute_ref_frame_stall_budget_ms(Duration::from_millis(20)),
            200
        );
        assert_eq!(
            compute_ref_frame_stall_budget_ms(Duration::from_millis(60)),
            240
        );
        assert_eq!(
            compute_ref_frame_stall_budget_ms(Duration::from_millis(150)),
            510
        );
        assert_eq!(
            compute_ref_frame_stall_budget_ms(Duration::from_millis(240)),
            780
        );
        assert_eq!(
            compute_ref_frame_stall_budget_ms(Duration::from_millis(400)),
            900
        );

        assert_eq!(
            compute_disposable_frame_stall_budget_ms(Duration::from_millis(20)),
            80
        );
        assert_eq!(
            compute_disposable_frame_stall_budget_ms(Duration::from_millis(150)),
            190
        );
        assert_eq!(
            compute_disposable_frame_stall_budget_ms(Duration::from_millis(240)),
            280
        );

        let make = |gop_id: u32, frame_id: u32, flags: u8| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: (gop_id as u64) * 1_000_000 + (frame_id as u64) * 16_667,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags,
        };

        // Case 1: 150ms RTT with 1 QUIC retransmit (~320ms in flight, > old 200ms REF_FRAME_STALL_MS
        // but < 510ms adaptive budget) MUST NOT trigger needs_idr!
        let mut state_150 = SendVideoState::default();
        let t0 = Instant::now();
        let rtt_150 = Duration::from_millis(150);
        assert!(
            !state_150
                .prepare_frame(&make(1, 0, VIDEO_FLAG_KEYFRAME), t0, rtt_150)
                .unwrap()
                .1
        );
        let p_task_150 = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let p_abort_150 = p_task_150.abort_handle();
        let disp_task_150 = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let disp_abort_150 = disp_task_150.abort_handle();
        state_150.in_flight.push(InFlightStream {
            gop_id: 1,
            is_keyframe: false,
            is_disposable: false,
            payload_bytes: 16 * 1024,
            started_at: t0,
            abort_handle: p_abort_150.clone(),
        });
        state_150.in_flight.push(InFlightStream {
            gop_id: 1,
            is_keyframe: false,
            is_disposable: true,
            payload_bytes: 6 * 1024,
            started_at: t0,
            abort_handle: disp_abort_150.clone(),
        });

        // At 160ms (> 1 RTT), disposable frame must still be alive (< 190ms budget)
        let (_, needs_idr_160) = state_150
            .prepare_frame(&make(1, 2, 0), t0 + Duration::from_millis(160), rtt_150)
            .unwrap();
        assert!(!needs_idr_160);
        tokio::task::yield_now().await;
        assert!(
            !disp_abort_150.is_finished(),
            "disposable frame at 150ms RTT must survive 1 RTT (160ms < 190ms)"
        );

        // At 320ms (1 retransmit on 150ms RTT), reference P-frame must NOT trigger false IDR storm;
        // disposable frame (> 190ms) is pruned cleanly.
        let (_, needs_idr_320) = state_150
            .prepare_frame(&make(1, 3, 0), t0 + Duration::from_millis(320), rtt_150)
            .unwrap();
        assert!(
            !needs_idr_320,
            "150ms RTT + 1 retransmit (320ms < 510ms) must NOT falsely flag needs_idr"
        );
        tokio::task::yield_now().await;
        assert!(disp_abort_150.is_finished());

        // Past 510ms budget (520ms), genuine stall triggers needs_idr once
        let (_, needs_idr_520) = state_150
            .prepare_frame(&make(1, 4, 0), t0 + Duration::from_millis(520), rtt_150)
            .unwrap();
        assert!(
            needs_idr_520,
            "stall past 510ms budget at 150ms RTT must flag needs_idr"
        );
        p_abort_150.abort();

        // Case 2: 240ms RTT with 1 QUIC retransmit (~520ms in flight < 780ms budget) MUST NOT trigger needs_idr!
        let mut state_240 = SendVideoState::default();
        let rtt_240 = Duration::from_millis(240);
        assert!(
            !state_240
                .prepare_frame(&make(1, 0, VIDEO_FLAG_KEYFRAME), t0, rtt_240)
                .unwrap()
                .1
        );
        let p_task_240 = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let p_abort_240 = p_task_240.abort_handle();
        state_240.in_flight.push(InFlightStream {
            gop_id: 1,
            is_keyframe: false,
            is_disposable: false,
            payload_bytes: 16 * 1024,
            started_at: t0,
            abort_handle: p_abort_240.clone(),
        });
        for elapsed_ms in [250u64, 480, 540, 750] {
            let (_, needs_idr) = state_240
                .prepare_frame(
                    &make(1, 2, 0),
                    t0 + Duration::from_millis(elapsed_ms),
                    rtt_240,
                )
                .unwrap();
            assert!(
                !needs_idr,
                "240ms RTT P-frame at {elapsed_ms}ms (< 780ms budget) must NOT trigger false needs_idr"
            );
        }
        let (_, stalled_240) = state_240
            .prepare_frame(&make(1, 3, 0), t0 + Duration::from_millis(800), rtt_240)
            .unwrap();
        assert!(
            stalled_240,
            "stall past 780ms budget at 240ms RTT must flag needs_idr"
        );
        p_abort_240.abort();
    }

    #[test]
    fn transport_configs_preserve_1200b_floor_and_high_bdp_windows() {
        let direct_dbg = format!("{:?}", build_transport_config());
        assert!(direct_dbg.contains("initial_mtu: 1200"), "{direct_dbg}");
        assert!(direct_dbg.contains("min_mtu: 1200"), "{direct_dbg}");
        assert!(
            direct_dbg.contains("mtu_discovery_config: None"),
            "{direct_dbg}"
        );
        assert!(direct_dbg.contains("initial_rtt: 50ms"), "{direct_dbg}");
        assert!(direct_dbg.contains("send_window: 16777216"), "{direct_dbg}");
        assert!(
            direct_dbg.contains("receive_window: 16777216"),
            "{direct_dbg}"
        );
        assert!(
            direct_dbg.contains("stream_receive_window: 8388608"),
            "{direct_dbg}"
        );
        assert!(
            direct_dbg.contains("datagram_receive_buffer_size: Some(1048576)"),
            "{direct_dbg}"
        );
        assert!(
            direct_dbg.contains("datagram_send_buffer_size: 1048576"),
            "{direct_dbg}"
        );

        let p2p_dbg = format!("{:?}", p2p::build_p2p_transport_config());
        assert!(p2p_dbg.contains("initial_mtu: 1200"), "{p2p_dbg}");
        assert!(p2p_dbg.contains("min_mtu: 1200"), "{p2p_dbg}");
        assert!(p2p_dbg.contains("mtu_discovery_config: None"), "{p2p_dbg}");
        assert!(p2p_dbg.contains("initial_rtt: 50ms"), "{p2p_dbg}");
        assert!(p2p_dbg.contains("send_window: 16777216"), "{p2p_dbg}");
        assert!(p2p_dbg.contains("receive_window: 16777216"), "{p2p_dbg}");
        assert!(
            p2p_dbg.contains("stream_receive_window: 8388608"),
            "{p2p_dbg}"
        );
        assert!(
            p2p_dbg.contains("datagram_receive_buffer_size: Some(1048576)"),
            "{p2p_dbg}"
        );
        assert!(
            p2p_dbg.contains("datagram_send_buffer_size: 1048576"),
            "{p2p_dbg}"
        );
    }

    #[tokio::test]
    async fn wan_150ms_1pct_quic_loopback_avoids_false_idr_storm_and_abr_collapse() {
        use std::collections::VecDeque;

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let srv_addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let front_sock = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let back_sock = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let proxy_addr = front_sock.local_addr().unwrap();
        let client_addr_slot: Arc<std::sync::Mutex<Option<SocketAddr>>> =
            Arc::new(std::sync::Mutex::new(None));

        let (c2s_tx, mut c2s_rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
        let (s2c_tx, mut s2c_rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();

        // 75ms each way = 150ms RTT + deterministic 1% packet drop after initial handshake (first 8 pkts clean).
        let front_rx_sock = front_sock.clone();
        let client_slot_w = client_addr_slot.clone();
        let c2s_read_task = tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            while let Ok((n, from)) = front_rx_sock.recv_from(&mut buf).await {
                *client_slot_w.lock().unwrap_or_else(|e| e.into_inner()) = Some(from);
                let _ = c2s_tx.send((
                    Instant::now() + Duration::from_millis(75),
                    buf[..n].to_vec(),
                ));
            }
        });
        let back_tx_sock = back_sock.clone();
        let c2s_write_task = tokio::spawn(async move {
            let mut q: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
            loop {
                if let Some((due, _)) = q.front().cloned() {
                    tokio::select! {
                        biased;
                        msg = c2s_rx.recv() => match msg {
                            Some(item) => q.push_back(item),
                            None => break,
                        },
                        _ = tokio::time::sleep_until(tokio::time::Instant::from_std(due)) => {
                            if let Some((_, pkt)) = q.pop_front() {
                                let _ = back_tx_sock.send_to(&pkt, srv_addr).await;
                            }
                        }
                    }
                } else {
                    match c2s_rx.recv().await {
                        Some(item) => q.push_back(item),
                        None => break,
                    }
                }
            }
        });

        let back_rx_sock = back_sock.clone();
        let s2c_read_task = tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            let mut pkt_seq: u64 = 0;
            while let Ok((n, _)) = back_rx_sock.recv_from(&mut buf).await {
                pkt_seq += 1;
                // Drop 1% of packets deterministically (every 100th packet after initial handshake)
                if pkt_seq > 12 && pkt_seq % 100 == 50 {
                    continue;
                }
                let _ = s2c_tx.send((
                    Instant::now() + Duration::from_millis(75),
                    buf[..n].to_vec(),
                ));
            }
        });
        let front_tx_sock = front_sock.clone();
        let client_slot_r = client_addr_slot.clone();
        let s2c_write_task = tokio::spawn(async move {
            let mut q: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
            loop {
                if let Some((due, _)) = q.front().cloned() {
                    tokio::select! {
                        biased;
                        msg = s2c_rx.recv() => match msg {
                            Some(item) => q.push_back(item),
                            None => break,
                        },
                        _ = tokio::time::sleep_until(tokio::time::Instant::from_std(due)) => {
                            if let Some((_, pkt)) = q.pop_front() {
                                let dst = *client_slot_r.lock().unwrap_or_else(|e| e.into_inner());
                                if let Some(dst) = dst {
                                    let _ = front_tx_sock.send_to(&pkt, dst).await;
                                }
                            }
                        }
                    }
                } else {
                    match s2c_rx.recv().await {
                        Some(item) => q.push_back(item),
                        None => break,
                    }
                }
            }
        });

        let idr_payload = Bytes::from(vec![0x5Au8; 64 * 1024]);
        let p_payload = Bytes::from(vec![0x3Cu8; 12 * 1024]);
        let total_p_frames = 24u32;

        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.expect("accept over 150ms proxy");
            let _ = sess.recv_control().await.unwrap();

            let mut abr = AbrController::new(20_000);
            let mut prev_stats = sess.connection_stats_snapshot();
            let mut min_abr_kbps = 20_000u32;
            let mut false_idr_count = 0usize;

            let stalled_idr = sess
                .send_video_frame(
                    VideoFrameHeader {
                        gop_id: 1,
                        frame_id: 0,
                        pts_us: 0,
                        width: 1920,
                        height: 1080,
                        codec: VideoCodec::Hevc,
                        flags: VIDEO_FLAG_KEYFRAME,
                    },
                    idr_payload,
                )
                .await
                .expect("send IDR");
            if stalled_idr {
                false_idr_count += 1;
            }

            for fid in 1..=total_p_frames {
                tokio::time::sleep(Duration::from_millis(33)).await;
                let stalled = sess
                    .send_video_frame(
                        VideoFrameHeader {
                            gop_id: 1,
                            frame_id: fid,
                            pts_us: u64::from(fid) * 33_333,
                            width: 1920,
                            height: 1080,
                            codec: VideoCodec::Hevc,
                            flags: 0,
                        },
                        p_payload.clone(),
                    )
                    .await
                    .expect("send P-frame");
                if stalled {
                    false_idr_count += 1;
                }
                if fid % 6 == 0 {
                    let cur = sess.connection_stats_snapshot();
                    let action = abr.on_network_sample(
                        TransportStatsSample {
                            rtt: sess.rtt(),
                            lost_packets_delta: cur.0.saturating_sub(prev_stats.0),
                            sent_packets_delta: cur.1.saturating_sub(prev_stats.1),
                            congestion_events_delta: cur.2.saturating_sub(prev_stats.2),
                            ..Default::default()
                        },
                        stalled,
                    );
                    prev_stats = cur;
                    min_abr_kbps = min_abr_kbps.min(action.target_bitrate_kbps);
                }
            }

            assert_eq!(
                false_idr_count, 0,
                "150ms RTT + 1% loss must trigger 0 false IDR storms"
            );
            assert!(
                min_abr_kbps >= 12_000,
                "ABR must not collapse on 150ms RTT + 1% loss: min_abr_kbps={min_abr_kbps}"
            );

            let _ = done_rx.await;
            server.close();
        });

        let (client, _, _) = connect_race(&[proxy_addr], Some(&fp), Duration::from_secs(5))
            .await
            .expect("connect via 150ms WAN proxy");
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();

        let mut received = 0usize;
        while received <= total_p_frames as usize {
            match tokio::time::timeout(Duration::from_secs(6), client.recv_media()).await {
                Ok(Ok(ReceivedMedia::Video { .. })) => received += 1,
                Ok(Ok(_)) => {}
                other => panic!("unexpected recv_media result after {received} frames: {other:?}"),
            }
        }
        assert_eq!(received, total_p_frames as usize + 1);

        let _ = done_tx.send(());
        client.close();
        srv_task.await.unwrap();
        c2s_read_task.abort();
        c2s_write_task.abort();
        s2c_read_task.abort();
        s2c_write_task.abort();
    }

    #[test]
    fn rtc_video_reorder_timeout_accommodates_240ms_wan_nack_while_preserving_stream_bounds() {
        // StreamPerFrame bounds remain untouched ([80ms, 200ms])
        assert_eq!(
            compute_video_reorder_timeout(Duration::from_millis(2)),
            Duration::from_millis(80)
        );
        assert_eq!(
            compute_video_reorder_timeout(Duration::from_millis(240)),
            Duration::from_millis(200)
        );

        // VelaRtc reorder bounds stay strictly >= FrameReassembler's delivery_deadline (260..=750ms)
        // so 5G & 240ms WAN NACKs and slow-paced IDRs never trip premature decoder keyframe freezes.
        assert_eq!(
            compute_rtc_video_reorder_timeout(Duration::from_millis(2), Duration::ZERO),
            Duration::from_millis(280)
        );
        assert_eq!(
            compute_rtc_video_reorder_timeout(Duration::from_millis(60), Duration::from_millis(30)),
            Duration::from_millis(310)
        );
        assert_eq!(
            compute_rtc_video_reorder_timeout(Duration::from_millis(150), Duration::from_millis(5)),
            Duration::from_millis(505)
        );
        assert_eq!(
            compute_rtc_video_reorder_timeout(Duration::from_millis(240), Duration::from_millis(8)),
            Duration::from_millis(784)
        );
        assert_eq!(
            compute_rtc_video_reorder_timeout(
                Duration::from_millis(400),
                Duration::from_millis(20)
            ),
            Duration::from_millis(800)
        );

        // Regression test: healing an older gap must re-anchor gap_started_at to the newer gap's
        // arrival timestamp rather than immediately expiring the newer gap!
        let t0 = Instant::now();
        let mut buf = VideoReorderBuffer::default();
        let mk = |fid: u32, is_idr: bool| VideoFrameHeader {
            gop_id: 1,
            frame_id: fid,
            pts_us: u64::from(fid) * 16_667,
            width: 1280,
            height: 720,
            codec: VideoCodec::H264,
            flags: if is_idr { VIDEO_FLAG_KEYFRAME } else { 0 },
        };
        assert!(
            buf.push_at(t0, mk(0, true), Bytes::from_static(b"idr"))
                .is_some()
        );
        // Gap 1: fid 1 missing; fid 2 arrives at t0 + 20ms
        assert!(
            buf.push_at(
                t0 + Duration::from_millis(20),
                mk(2, false),
                Bytes::from_static(b"f2")
            )
            .is_none()
        );
        // Gap 2: fid 3 missing; fid 4 arrives much later at t0 + 170ms
        assert!(
            buf.push_at(
                t0 + Duration::from_millis(170),
                mk(4, false),
                Bytes::from_static(b"f4")
            )
            .is_none()
        );
        // Gap 1 heals at t0 + 180ms: fid 1 arrives and fid 2 drains cleanly
        assert!(
            buf.push_at(
                t0 + Duration::from_millis(180),
                mk(1, false),
                Bytes::from_static(b"f1")
            )
            .is_some()
        );
        assert_eq!(buf.pop_ready().unwrap().0.frame_id, 2);
        // At t0 + 210ms (190ms after Gap 1, but ONLY 40ms after Gap 2 started at t0+170ms!),
        // fid 4 MUST NOT prematurely time out under a 180ms timeout!
        assert!(
            buf.pop_timed_out_with(t0 + Duration::from_millis(210), Duration::from_millis(180))
                .is_none(),
            "healing Gap 1 must re-anchor gap_started_at to Gap 2's arrival (t0+170ms)"
        );
        // At t0 + 350ms (180ms after t0 + 170ms), Gap 2 times out cleanly
        assert_eq!(
            buf.pop_timed_out_with(t0 + Duration::from_millis(350), Duration::from_millis(180))
                .unwrap()
                .0
                .frame_id,
            4
        );
    }

    #[tokio::test]
    async fn rtc_capabilities_0x09_stream_survives_strict_legacy_v07_host_and_activates_v08_peer() {
        use vela_protocol::{Orientation, PROTOCOL_VERSION, VIDEO_FLAG_KEYFRAME, VideoCodec};

        tls::install_crypto_provider();
        let identity = HostIdentity::generate_ephemeral().unwrap();
        let fp: String = identity
            .fingerprint
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let mut server_config = tls::build_server_config(&identity).unwrap();
        server_config.transport_config(build_transport_config());
        let legacy_ep = Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap()).unwrap();
        let legacy_addr = legacy_ep.local_addr().unwrap();

        let stopped_unknown_uni = Arc::new(AtomicBool::new(false));
        let saw_discriminant_59 = Arc::new(AtomicBool::new(false));
        let stopped_flag = stopped_unknown_uni.clone();
        let saw_59_flag = saw_discriminant_59.clone();

        // Simulate a strict legacy v0.7.4 host:
        // - Unknown uni-stream kind 0x09 is dropped via `uni.stop(0)` (exact v0.6.2/v0.7.0/v0.7.4 behavior).
        // - Stream 0 immediately disconnects the session if postcard discriminant >= 59 ever arrives.
        let legacy_host_task = tokio::spawn(async move {
            let incoming = legacy_ep.accept().await.expect("legacy incoming");
            let conn = incoming.await.expect("legacy handshake");
            let (mut ctrl_send, mut ctrl_recv) = conn.accept_bi().await.expect("legacy bi");

            let uni_conn = conn.clone();
            let uni_task = tokio::spawn(async move {
                while let Ok(mut uni) = uni_conn.accept_uni().await {
                    let mut kind = [0u8; 1];
                    if uni.read_exact(&mut kind).await.is_ok() && kind[0] == 0x09 {
                        stopped_flag.store(true, Ordering::SeqCst);
                        let _ = uni.stop(0u32.into());
                    }
                }
            });

            async fn read_legacy_ctrl(
                recv: &mut quinn::RecvStream,
                conn: &quinn::Connection,
                saw_59: &AtomicBool,
            ) -> Option<ControlMessage> {
                let mut len_buf = [0u8; 4];
                recv.read_exact(&mut len_buf).await.ok()?;
                let len = u32::from_be_bytes(len_buf) as usize;
                let mut body = vec![0u8; len];
                recv.read_exact(&mut body).await.ok()?;
                if body.first().copied().unwrap_or(0) >= 59 {
                    saw_59.store(true, Ordering::SeqCst);
                    conn.close(1u32.into(), b"legacy_v07_unknown_discriminant_59");
                    return None;
                }
                decode_control(&body).ok()
            }

            let first = read_legacy_ctrl(&mut ctrl_recv, &conn, &saw_59_flag).await;
            assert!(matches!(first, Some(ControlMessage::Hello { .. })));

            let ack = encode_control(&ControlMessage::HelloAck {
                protocol_version: PROTOCOL_VERSION,
                host_name: "Legacy-v0.7.4-Host".into(),
                display_width: 1920,
                display_height: 1080,
                scale: 2,
                orientation: Orientation::Landscape,
                active_codec: VideoCodec::Hevc,
            })
            .unwrap();
            ctrl_send.write_all(&ack).await.unwrap();

            // Wait for client's follow-up Ping (proving 0x09 never broke Stream 0).
            let second = read_legacy_ctrl(&mut ctrl_recv, &conn, &saw_59_flag).await;
            assert!(
                matches!(second, Some(ControlMessage::Ping { ts_us: 4242 })),
                "expected Ping after HelloAck with zero Stream-0 discriminant 59, got {second:?}"
            );
            let pong = encode_control(&ControlMessage::Pong {
                ts_us: 4242,
                rtt_us: 1000,
                fps: 60,
                bitrate_kbps: 20_000,
            })
            .unwrap();
            ctrl_send.write_all(&pong).await.unwrap();

            // Keep alive briefly until client closes cleanly.
            let _ = tokio::time::timeout(Duration::from_millis(400), conn.closed()).await;
            uni_task.abort();
        });

        let (client, _, _) = connect_race(&[legacy_addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect to legacy v0.7.4 host");
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Vela-v0.8-Client".into(),
                width: 1920,
                height: 1080,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        let ack = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(ack, ControlMessage::HelloAck { .. }));

        // Send v0.8 capability advertisement on 0x09 uni-stream (NOT Stream-0 discriminant 59).
        client
            .send_rtc_capabilities_stream(VelaSession::local_rtc_capabilities_header())
            .await
            .expect("0x09 capability stream must succeed or gracefully ignore legacy STOP_SENDING");

        client
            .send_control(&ControlMessage::Ping { ts_us: 4242 })
            .await
            .unwrap();
        let pong = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(pong, ControlMessage::Pong { ts_us: 4242, .. }));
        assert!(
            !client.is_closed(),
            "client must stay connected to legacy v0.7.4 host"
        );
        assert!(
            !saw_discriminant_59.load(Ordering::SeqCst),
            "legacy v0.7.4 host must NEVER observe Stream-0 discriminant 59"
        );
        assert!(
            stopped_unknown_uni.load(Ordering::SeqCst),
            "legacy v0.7.4 host must receive and harmlessly STOP_SENDING(0) the 0x09 uni-stream"
        );
        client.set_rtc_routing_policy(rtc::RtcRoutingPolicy::ForceRtcIfNegotiated);
        let hdr = VideoFrameHeader {
            gop_id: 1,
            frame_id: 1,
            pts_us: 16_667,
            width: 1280,
            height: 720,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let _ = client
            .send_video_frame(hdr, Bytes::from_static(&[0, 0, 0, 1, 0x26]))
            .await
            .unwrap();
        assert_eq!(
            client.video_transport_mode(),
            rtc::VideoTransportMode::StreamPerFrame,
            "v0.8 client talking to legacy v0.7.4 host must stay pinned to StreamPerFrame"
        );
        client.close();
        let _ = tokio::time::timeout(Duration::from_secs(2), legacy_host_task).await;

        // Part 2: v0.8 <-> v0.8 over 0x09 uni-stream activates VelaRtc cleanly on BOTH sides.
        let v08_server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let v08_addr = v08_server.local_addr().unwrap();
        let v08_fp = v08_server.fingerprint_hex();
        let accept_task = tokio::spawn(async move { v08_server.accept().await.unwrap() });
        let (c2, _, _) = connect_race(&[v08_addr], Some(&v08_fp), Duration::from_secs(3))
            .await
            .unwrap();
        c2.send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        let s2 = tokio::time::timeout(Duration::from_secs(3), accept_task)
            .await
            .expect("v0.8 server accept timeout")
            .unwrap();
        let caps = VelaSession::local_rtc_capabilities_header();
        c2.send_rtc_capabilities_stream(caps).await.unwrap();
        let srv_got = tokio::time::timeout(Duration::from_secs(2), s2.recv_rtc_capabilities())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(srv_got, caps);
        s2.send_rtc_capabilities_stream(caps).await.unwrap();
        let cli_got = tokio::time::timeout(Duration::from_secs(2), c2.recv_rtc_capabilities())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cli_got, caps);
        s2.set_rtc_routing_policy(rtc::RtcRoutingPolicy::ForceRtcIfNegotiated);
        c2.set_rtc_routing_policy(rtc::RtcRoutingPolicy::ForceRtcIfNegotiated);
        let _ = s2
            .send_video_frame(hdr, Bytes::from_static(&[0, 0, 0, 1, 0x26]))
            .await
            .unwrap();
        let _ = c2
            .send_video_frame(hdr, Bytes::from_static(&[0, 0, 0, 1, 0x26]))
            .await
            .unwrap();
        assert_eq!(s2.video_transport_mode(), rtc::VideoTransportMode::VelaRtc);
        assert_eq!(c2.video_transport_mode(), rtc::VideoTransportMode::VelaRtc);

        // Exiting an active VelaRtc stint back to StreamPerFrame MUST fence on a clean IDR so
        // pacer/NACK teardown never emits an orphaned mid-GOP P-frame that stalls the viewer,
        // and caller `ref_stalled = true` ABR notifications during that fence MUST NOT collapse bitrate.
        s2.set_abr_caps(50_000, 60);
        s2.seed_abr_rate(50_000, 60);
        s2.set_rtc_routing_policy(rtc::RtcRoutingPolicy::ForceStream);
        let p_after_exit = VideoFrameHeader {
            gop_id: 1,
            frame_id: 2,
            pts_us: 33_334,
            width: 1280,
            height: 720,
            codec: VideoCodec::Hevc,
            flags: 0,
        };
        let exit_needs_idr = s2
            .send_video_frame(p_after_exit, Bytes::from_static(&[0, 0, 0, 1, 0x02]))
            .await
            .unwrap();
        assert!(
            exit_needs_idr,
            "exiting active VelaRtc back to StreamPerFrame must request a clean IDR instead of emitting an orphaned P-frame"
        );
        let abr_during_fence = s2.on_stream_abr_sample(
            TransportStatsSample {
                rtt: Duration::from_millis(2),
                ..TransportStatsSample::default()
            },
            true,
        );
        assert_eq!(
            abr_during_fence.target_bitrate_kbps, 50_000,
            "handoff IDR fence must not trigger false 0.70x ref_stalled ABR collapse on clean LAN"
        );
        let idr_after_exit = VideoFrameHeader {
            gop_id: 2,
            frame_id: 3,
            pts_us: 50_000,
            width: 1280,
            height: 720,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let idr_cleared = s2
            .send_video_frame(idr_after_exit, Bytes::from_static(&[0, 0, 0, 1, 0x26]))
            .await
            .unwrap();
        assert!(
            !idr_cleared,
            "clean IDR must clear StreamPerFrame exit fence"
        );

        // Re-entering VelaRtc on a non-keyframe P-frame MUST also fence on a clean IDR instead of
        // emitting an orphaned P-frame after abort_all_for_rtc_handoff(), and bouncing back to
        // StreamPerFrame before any RTC frame commits must preserve the StreamPerFrame IDR fence.
        s2.set_rtc_routing_policy(rtc::RtcRoutingPolicy::ForceRtcIfNegotiated);
        let p_on_enter = VideoFrameHeader {
            gop_id: 2,
            frame_id: 4,
            pts_us: 66_667,
            width: 1280,
            height: 720,
            codec: VideoCodec::Hevc,
            flags: 0,
        };
        let enter_needs_idr = s2
            .send_video_frame(p_on_enter, Bytes::from_static(&[0, 0, 0, 1, 0x02]))
            .await
            .unwrap();
        assert!(
            enter_needs_idr,
            "entering VelaRtc on a mid-GOP P-frame must request a clean IDR instead of emitting an orphaned P-frame"
        );
        s2.set_rtc_routing_policy(rtc::RtcRoutingPolicy::ForceStream);
        let bounce_needs_idr = s2
            .send_video_frame(
                VideoFrameHeader {
                    gop_id: 2,
                    frame_id: 5,
                    pts_us: 83_334,
                    width: 1280,
                    height: 720,
                    codec: VideoCodec::Hevc,
                    flags: 0,
                },
                Bytes::from_static(&[0, 0, 0, 1, 0x02]),
            )
            .await
            .unwrap();
        assert!(
            bounce_needs_idr,
            "bouncing VelaRtc -> StreamPerFrame before first RTC commit must preserve StreamPerFrame IDR fence"
        );
        c2.close();
        s2.close();
    }

    #[tokio::test]
    async fn abr_stats_snapshot_reports_live_cwnd_and_monotonic_fast_input_and_cursor_dgrams() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let accept_task = tokio::spawn(async move { server.accept().await.unwrap() });
        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        let srv_sess = tokio::time::timeout(Duration::from_secs(3), accept_task)
            .await
            .expect("accept timeout")
            .unwrap();

        let snap0 = srv_sess.connection_abr_stats_snapshot();
        assert!(
            snap0.cwnd_bytes > 0,
            "live QUIC session must report positive cwnd_bytes, got {snap0:?}"
        );

        // Send a video burst alongside rapid pointer + cursor updates and confirm cwnd/sent_bytes
        // track live traffic while pointer/cursor datagrams stay strictly monotonic.
        let hdr = VideoFrameHeader {
            gop_id: 1,
            frame_id: 0,
            pts_us: 0,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let _ = srv_sess
            .send_video_frame(hdr, Bytes::from(vec![0x5Au8; 16_000]))
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(3), client.recv_media())
            .await
            .expect("video timeout")
            .expect("video frame");
        let snap1 = srv_sess.connection_abr_stats_snapshot();
        assert!(
            snap1.sent_bytes > snap0.sent_bytes,
            "sent_bytes must advance after video transmission: before={} after={}",
            snap0.sent_bytes,
            snap1.sent_bytes
        );

        for i in 1..=32u32 {
            client
                .send_fast_input(FastInputPacket {
                    op: FastInputOp::PointerMove as u8,
                    flags: 0,
                    aux: 0,
                    f0: i as f32,
                    f1: i as f32,
                    f2: 0.0,
                    f3: 0.0,
                    f4: 0.0,
                })
                .await
                .unwrap();
            srv_sess
                .send_cursor_update(
                    CursorUpdateHeader {
                        visible: true,
                        x_norm: (i as f32) / 32.0,
                        y_norm: 0.5,
                        hot_x: 0,
                        hot_y: 0,
                        width: 16,
                        height: 16,
                        shape_hash: 1,
                        img_len: 0,
                        in_bounds: true,
                        input_echo_seq: 0,
                    },
                    Bytes::new(),
                )
                .await
                .unwrap();
        }

        let mut last_x = 0.0f32;
        let mut received_inputs = 0u32;
        while received_inputs < 16 {
            let pkt = tokio::time::timeout(Duration::from_secs(2), srv_sess.recv_fast_input())
                .await
                .expect("fast input timeout")
                .expect("fast input");
            assert!(
                pkt.f0 >= last_x,
                "FastInput datagrams must arrive strictly monotonically: prev={last_x} cur={}",
                pkt.f0
            );
            last_x = pkt.f0;
            received_inputs += 1;
        }

        let mut last_cx = 0.0f32;
        let mut received_cursors = 0u32;
        while received_cursors < 16 {
            let (chdr, _) =
                tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
                    .await
                    .expect("cursor timeout")
                    .expect("cursor update");
            assert!(
                chdr.x_norm >= last_cx,
                "CursorPosition datagrams must arrive strictly monotonically: prev={last_cx} cur={}",
                chdr.x_norm
            );
            last_cx = chdr.x_norm;
            received_cursors += 1;
        }

        client.close();
        srv_sess.close();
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

    #[tokio::test]
    async fn dual_stack_server_accepts_ipv4_ipv6_and_usb_bridge_clients() {
        // Binding `0.0.0.0:0` must bind dual-stack `[::]:port` (IPV6_V6ONLY=false) when IPv6 is
        // available, accepting IPv4 (`127.0.0.1`), native IPv6 (`[::1]`), and USB bridge clients
        // on the SAME server instance.
        for bind_spec in ["0.0.0.0:0", "[::]:0"] {
            let server = VelaServer::bind(bind_spec.parse().unwrap(), None)
                .unwrap_or_else(|e| panic!("VelaServer::bind({bind_spec}) failed: {e}"));
            let local_addr = server.local_addr().unwrap();
            let port = local_addr.port();
            let fp = server.fingerprint_hex();
            let usb_port = server
                .usb_bridge_port()
                .expect("dual-stack server must expose UsbBridgeServer port");

            // 1. IPv4 client (`127.0.0.1:port`)
            let v4_addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
            let v4_cands = [v4_addr];
            let ((v4_cli, v4_connected), v4_srv_res) = tokio::join!(
                async {
                    let (cli, connected, _) =
                        connect_race(&v4_cands, Some(&fp), Duration::from_secs(3))
                            .await
                            .expect("IPv4 client must connect");
                    cli.send_control(&ControlMessage::Ping { ts_us: 101 })
                        .await
                        .unwrap();
                    (cli, connected)
                },
                tokio::time::timeout(Duration::from_secs(5), server.accept())
            );
            let v4_srv = v4_srv_res
                .expect("IPv4 accept timeout")
                .expect("server must accept IPv4 client");
            assert_eq!(v4_connected, v4_addr);
            assert!(
                v4_srv.remote_address().is_ipv4(),
                "IPv4-mapped address must normalize to IPv4, got {}",
                v4_srv.remote_address()
            );
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), v4_srv.recv_control())
                    .await
                    .unwrap()
                    .unwrap(),
                ControlMessage::Ping { ts_us: 101 }
            );
            v4_cli.close();
            v4_srv.close();

            // 2. Native IPv6 client (`[::1]:port`) when OS bound dual-stack IPv6
            if local_addr.is_ipv6() {
                let v6_addr: SocketAddr = format!("[::1]:{port}").parse().unwrap();
                let v6_cands = [v6_addr];
                let ((v6_cli, v6_connected), v6_srv_res) = tokio::join!(
                    async {
                        let (cli, connected, _) =
                            connect_race(&v6_cands, Some(&fp), Duration::from_secs(3))
                                .await
                                .expect("IPv6 client must connect");
                        cli.send_control(&ControlMessage::Ping { ts_us: 202 })
                            .await
                            .unwrap();
                        (cli, connected)
                    },
                    tokio::time::timeout(Duration::from_secs(5), server.accept())
                );
                let v6_srv = v6_srv_res
                    .expect("IPv6 accept timeout")
                    .expect("server must accept IPv6 client");
                assert_eq!(v6_connected, v6_addr);
                assert!(
                    v6_srv.remote_address().is_ipv6(),
                    "native IPv6 client must keep IPv6 remote_address, got {}",
                    v6_srv.remote_address()
                );
                assert!(
                    v6_srv.remote_label().starts_with("[::1]:"),
                    "expected [::1]:<port> label, got {}",
                    v6_srv.remote_label()
                );
                assert_eq!(
                    tokio::time::timeout(Duration::from_secs(2), v6_srv.recv_control())
                        .await
                        .unwrap()
                        .unwrap(),
                    ControlMessage::Ping { ts_us: 202 }
                );
                v6_cli.close();
                v6_srv.close();
            }

            // 3. USB wired bridge client (`UsbOnly`) must still work seamlessly on dual-stack server.
            let ((usb_cli, usb_label), usb_srv_res) = tokio::join!(
                async {
                    let (cli, label, _) = connect_race_with_options(
                        &[],
                        Some(&fp),
                        None,
                        false,
                        None,
                        Some(usb_port),
                        UsbTransportPriority::UsbOnly,
                        Duration::from_secs(3),
                    )
                    .await
                    .expect("USB bridge client must connect");
                    cli.send_control(&ControlMessage::Ping { ts_us: 303 })
                        .await
                        .unwrap();
                    (cli, label)
                },
                tokio::time::timeout(Duration::from_secs(5), server.accept())
            );
            let usb_srv = usb_srv_res
                .expect("USB accept timeout")
                .expect("server must accept USB bridge client");
            assert_eq!(usb_label, "usb:wired");
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), usb_srv.recv_control())
                    .await
                    .unwrap()
                    .unwrap(),
                ControlMessage::Ping { ts_us: 303 }
            );
            usb_cli.close();
            usb_srv.close();
            server.close();
        }
    }

    #[test]
    fn delay_bounded_bbr_trims_cwnd_on_zero_loss_bufferbloat_and_caps_wan_cwnd() {
        use quinn::congestion::ControllerFactory;

        let t0 = Instant::now();
        let factory = Arc::new(DelayBoundedBbrConfig::default());
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");
        assert_eq!(ctrl.effective_window(), DIRECT_QUIC_INITIAL_WINDOW_BYTES);

        // Simulate baseline 92ms TCP-DERP tunnel with 0% loss, then queue bloat -> 320ms -> 610ms.
        let t1 = t0 + Duration::from_millis(100);
        ctrl.handle_ack_rtt(t1, t0, 12_000, false, Duration::from_millis(92));
        let pre_bloat = ctrl.effective_window();
        assert_eq!(ctrl.path_max_cwnd(), DIRECT_QUIC_WAN_MAX_CWND_BYTES);

        // Two consecutive bloated ACK batches (320ms >> 92ms + 50ms) trigger smooth 0.75x trim
        // even with zero packet loss!
        let t2 = t1 + Duration::from_millis(200);
        ctrl.handle_ack_rtt(t2, t1, 12_000, false, Duration::from_millis(320));
        let t3 = t2 + Duration::from_millis(20);
        ctrl.handle_ack_rtt(t3, t1, 12_000, false, Duration::from_millis(340));
        let after_bloat = ctrl.effective_window();
        assert!(
            after_bloat < pre_bloat,
            "expected delay-driven cwnd trim on zero-loss DERP bloat: pre={pre_bloat}, after={after_bloat}"
        );
        assert!(after_bloat >= DIRECT_QUIC_MIN_WINDOW_BYTES);

        // Once queue drains back near baseline (100ms), delay_cap smoothly relaxes upward.
        let t4 = t3 + Duration::from_millis(400);
        ctrl.handle_ack_rtt(t4, t3, 24_000, false, Duration::from_millis(100));
        assert!(ctrl.state.delay_cap_bytes() > after_bloat);

        // 20s sliding window re-anchors cleanly when roaming to a 2ms LAN (4 MiB ceiling).
        let t_lan = t4 + Duration::from_secs(25);
        ctrl.handle_ack_rtt(
            t_lan,
            t_lan - Duration::from_millis(2),
            12_000,
            false,
            Duration::from_millis(2),
        );
        assert_eq!(ctrl.path_max_cwnd(), DIRECT_QUIC_LAN_MAX_CWND_BYTES);
    }

    #[test]
    fn delay_bounded_bbr_ignores_app_limited_5g_drx_rtt_spikes() {
        use quinn::congestion::ControllerFactory;

        let t0 = Instant::now();
        let factory = Arc::new(DelayBoundedBbrConfig::default());
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");

        // Establish 35ms 5G baseline.
        let t1 = t0 + Duration::from_millis(100);
        ctrl.handle_ack_rtt(t1, t0, 12_000, false, Duration::from_millis(35));
        let baseline_cwnd = ctrl.effective_window();

        // Static desktop 5G RRC/DRX sleep spikes keepalive RTT to 108ms -> 209ms -> 367ms
        // while `app_limited == true` (and tiny keepalive bytes). Must NEVER slash cwnd!
        for (i, rtt_ms) in [108u64, 209, 367, 290, 180].into_iter().enumerate() {
            let ti = t1 + Duration::from_millis(250 * (i as u64 + 1));
            ctrl.handle_ack_rtt(
                ti,
                ti - Duration::from_millis(rtt_ms),
                64,
                true,
                Duration::from_millis(rtt_ms),
            );
            assert_eq!(
                ctrl.effective_window(),
                baseline_cwnd,
                "app-limited 5G DRX RTT spike ({rtt_ms}ms) must never slash cwnd"
            );
        }
        assert_eq!(ctrl.state.delay_cap_bytes(), u64::MAX);
    }

    #[test]
    fn delay_bounded_bbr_honors_rtc_bdp_floor_on_flat_rtt_but_backs_off_on_bloat() {
        use quinn::congestion::{Controller, ControllerFactory};

        let t0 = Instant::now();
        let rtc_floor_atomic = Arc::new(AtomicU64::new(0));
        let factory = Arc::new(DelayBoundedBbrConfig::with_rtc_cwnd_floor(
            rtc_floor_atomic.clone(),
        ));
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");

        // Establish 150ms WAN baseline.
        let t1 = t0 + Duration::from_millis(160);
        ctrl.handle_ack_rtt(t1, t0, 12_000, false, Duration::from_millis(150));

        // 1. With VelaRtc inactive (floor == 0), repeated random loss events do not collapse BBR
        //    below the 16 KiB floor.
        for i in 1..=6u64 {
            let sent_i = t1 + Duration::from_millis((i - 1) * 150);
            let now_i = sent_i + Duration::from_millis(150);
            ctrl.on_congestion_event(now_i, sent_i, false, 1200);
        }
        assert!(ctrl.effective_window() >= DIRECT_QUIC_MIN_WINDOW_BYTES);

        // 2. When VelaRtc activates at 12 Mbps on 150ms RTT, BDP floor (~303 KiB) protects cwnd
        //    under flat-RTT random losses (never starving the pacer to 16 KiB).
        let expected_floor = compute_rtc_cwnd_floor_bytes(12_000_000, Duration::from_millis(150));
        assert!((200_000..=DIRECT_QUIC_WAN_MAX_CWND_BYTES).contains(&expected_floor));
        rtc_floor_atomic.store(expected_floor, Ordering::Relaxed);
        assert_eq!(ctrl.effective_window(), expected_floor);
        let t_loss = t1 + Duration::from_secs(2);
        ctrl.on_congestion_event(t_loss, t_loss - Duration::from_millis(100), false, 1200);
        assert_eq!(ctrl.effective_window(), expected_floor);

        // 3. Genuine standing bufferbloat (150ms -> 280ms) overrides the RTC floor safely.
        let t2 = t_loss + Duration::from_millis(200);
        ctrl.handle_ack_rtt(t2, t_loss, 24_000, false, Duration::from_millis(280));
        let t3 = t2 + Duration::from_millis(50);
        ctrl.handle_ack_rtt(t3, t_loss, 24_000, false, Duration::from_millis(290));
        assert!(
            ctrl.effective_window() < expected_floor,
            "standing bufferbloat must override rtc_cwnd_floor"
        );

        // 4. Persistent congestion (RTO blackout) collapses to 2 * MTU (< 16 KiB).
        ctrl.handle_ack_rtt(
            t3 + Duration::from_millis(200),
            t3,
            24_000,
            false,
            Duration::from_millis(150),
        );
        ctrl.on_congestion_event(t3 + Duration::from_millis(300), t3, true, 12_000);
        assert!(
            ctrl.effective_window() < DIRECT_QUIC_MIN_WINDOW_BYTES,
            "persistent congestion must collapse below 16 KiB: {}",
            ctrl.effective_window()
        );
    }

    #[test]
    fn delay_bounded_bbr_skips_uninitialized_initial_rtt_on_high_rtt_wan() {
        use quinn::congestion::ControllerFactory;

        let t0 = Instant::now();
        let rtc_floor_atomic = Arc::new(AtomicU64::new(0));
        let factory = Arc::new(DelayBoundedBbrConfig::with_rtc_cwnd_floor(
            rtc_floor_atomic.clone(),
        ));
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");

        // First ACK batch arrives after 240ms while RttEstimator still reports synthetic 50ms.
        let t_first_ack = t0 + Duration::from_millis(240);
        assert!(
            ctrl.state.should_skip_uninitialized_initial_rtt(
                t_first_ack,
                t0,
                QUIC_INITIAL_RTT,
                QUIC_INITIAL_RTT,
            ),
            "uninitialized 50ms initial RTT must be skipped when actual sample is 240ms"
        );
        assert_eq!(ctrl.state.min_rtt, None);

        // Once RttEstimator updates to real 240ms RTT, it anchors min_rtt cleanly with no 20s bloat.
        let t_second_ack = t_first_ack + Duration::from_millis(20);
        assert!(!ctrl.state.should_skip_uninitialized_initial_rtt(
            t_second_ack,
            t0 + Duration::from_millis(20),
            Duration::from_millis(240),
            Duration::from_millis(240),
        ));
        ctrl.handle_ack_rtt(
            t_second_ack,
            t0 + Duration::from_millis(20),
            12_000,
            false,
            Duration::from_millis(240),
        );
        assert_eq!(ctrl.state.min_rtt, Some(Duration::from_millis(240)));

        // Cooperative VelaRtc BDP floor (20 Mbps @ 240ms = 810 KiB <= 1 MiB) takes effect immediately.
        let floor = compute_rtc_cwnd_floor_bytes(20_000_000, Duration::from_millis(240));
        assert!(floor > 700_000 && floor <= DIRECT_QUIC_WAN_MAX_CWND_BYTES);
        rtc_floor_atomic.store(floor, Ordering::Relaxed);
        assert_eq!(ctrl.effective_window(), floor);
    }

    #[test]
    fn delay_bounded_bbr_min_rtt_window_stays_o1_bounded_under_high_ack_rate() {
        use quinn::congestion::ControllerFactory;

        let t0 = Instant::now();
        let factory = Arc::new(DelayBoundedBbrConfig::default());
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");

        // Feed 10,000 ACKs over 25s (400 ACKs/s). First 4s contain a 2ms low, later 21s stay at 12ms.
        for i in 0..10_000u64 {
            let now = t0 + Duration::from_micros(i * 2_500);
            let rtt_ms = if now.duration_since(t0) < Duration::from_secs(4) {
                2 + (i % 5)
            } else {
                12 + (i % 5)
            };
            ctrl.handle_ack_rtt(now, now, 1_200, false, Duration::from_millis(rtt_ms));
            assert!(
                ctrl.state.min_rtt_window_len() <= 81,
                "min_rtt_window exceeded O(1) bucket bound: len={} at i={i}",
                ctrl.state.min_rtt_window_len()
            );
            if i == 1_600 {
                assert_eq!(ctrl.state.min_rtt, Some(Duration::from_millis(2)));
            }
        }
        // After 25s, the early 2ms bucket (>20s old) must have expired cleanly.
        assert_eq!(ctrl.state.min_rtt, Some(Duration::from_millis(12)));
    }

    #[test]
    fn delay_bounded_bbr_preserves_full_throughput_under_3_percent_random_cellular_loss() {
        use quinn::congestion::{Controller, ControllerFactory};

        let t0 = Instant::now();
        let rtc_floor_atomic = Arc::new(AtomicU64::new(0));
        let factory = Arc::new(DelayBoundedBbrConfig::with_rtc_cwnd_floor(
            rtc_floor_atomic.clone(),
        ));
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");

        // Establish 50ms 5G cellular link with 20 Mbps RTC BDP floor (~168 KiB).
        let floor = compute_rtc_cwnd_floor_bytes(20_000_000, Duration::from_millis(50));
        rtc_floor_atomic.store(floor, Ordering::Relaxed);

        let mut now = t0 + Duration::from_millis(50);
        ctrl.handle_ack_rtt(now, t0, 125_000, false, Duration::from_millis(50));
        assert_eq!(ctrl.effective_window(), floor);

        // Simulate 12 consecutive RTTs of 3% random packet loss (3 packets = 3,600 B lost vs
        // ~120,000 B acked per 50ms RTT = ~2.9% loss): `delay_cap_bytes` MUST remain uncapped!
        for _ in 0..12 {
            for tick in 0..3u64 {
                now += Duration::from_millis(15);
                ctrl.handle_ack_rtt(
                    now,
                    now - Duration::from_millis(50),
                    40_000,
                    false,
                    Duration::from_millis(50),
                );
                ctrl.on_congestion_event(now, now - Duration::from_millis(50), false, 1_200);
                let _ = tick;
            }
            assert_eq!(
                ctrl.state.delay_cap_bytes(),
                u64::MAX,
                "3% random cellular loss must never engage WAN delay_cap"
            );
            assert_eq!(
                ctrl.state.loss_cap_bytes(),
                u64::MAX,
                "3% random cellular loss must never engage WAN burst-loss loss_cap"
            );
            assert!(
                ctrl.effective_window() >= floor,
                "3% random cellular loss must preserve full RTC BDP throughput floor"
            );
        }
    }

    #[test]
    fn delay_bounded_bbr_trims_wan_cwnd_and_caps_rtc_floor_on_severe_burst_loss() {
        use quinn::congestion::{Controller, ControllerFactory};

        let t0 = Instant::now();
        let rtc_floor_atomic = Arc::new(AtomicU64::new(0));
        let factory = Arc::new(DelayBoundedBbrConfig::with_rtc_cwnd_floor(
            rtc_floor_atomic.clone(),
        ));
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");

        // Establish 80ms Tailscale/WireGuard WAN link where ACK compression pushed cwnd to 1 MiB.
        rtc_floor_atomic.store(DIRECT_QUIC_WAN_MAX_CWND_BYTES, Ordering::Relaxed);
        let t1 = t0 + Duration::from_millis(80);
        ctrl.handle_ack_rtt(t1, t0, 54_000, false, Duration::from_millis(80));
        assert_eq!(ctrl.effective_window(), DIRECT_QUIC_WAN_MAX_CWND_BYTES);

        // Shallow WAN router queue blows out (`lost=283/328` ~ 340 KB lost vs 54 KB acked = 86% loss):
        // must immediately engage `delay_cap_bytes` at `0.70x` and override `rtc_cwnd_floor`!
        let t2 = t1 + Duration::from_millis(20);
        ctrl.on_congestion_event(t2, t1, false, 339_600);
        let after_first_burst = ctrl.effective_window();
        let expected_first = (DIRECT_QUIC_WAN_MAX_CWND_BYTES * 7) / 10;
        assert_eq!(
            after_first_burst, expected_first,
            "severe 86% WAN burst loss must trim 1 MiB cwnd by 0.70x immediately"
        );
        assert!(ctrl.state.loss_cap_bytes() < DIRECT_QUIC_WAN_MAX_CWND_BYTES);

        // A second severe burst after cooldown trims further (`0.70x` again), never pinned at 1 MiB.
        let t3 = t2 + Duration::from_millis(200);
        ctrl.on_congestion_event(t3, t2, false, 150_000);
        let after_second_burst = ctrl.effective_window();
        assert!(
            after_second_burst < after_first_burst,
            "repeated severe WAN burst loss must keep backing off: first={after_first_burst}, second={after_second_burst}"
        );
        assert!(after_second_burst >= DIRECT_QUIC_MIN_WINDOW_BYTES);

        // Clean ACKs after cooldown smoothly relax `loss_cap_bytes` upward gently (not Slow-Start
        // +100%/RTT back to 1 MiB in a single RTT on shallow drop-tail queues).
        let t4 = t3 + Duration::from_millis(250);
        ctrl.handle_ack_rtt(t4, t3, 24_000, false, Duration::from_millis(82));
        assert!(ctrl.state.loss_cap_bytes() > after_second_burst);
        assert!(
            ctrl.state.loss_cap_bytes() < after_second_burst + 24_000,
            "post-loss recovery must be gentle congestion avoidance, not 1:1 Slow Start"
        );
    }

    #[test]
    fn delay_bounded_bbr_overrides_rtc_floor_on_incremental_congestion_burst_events() {
        use quinn::congestion::{Controller, ControllerFactory};

        let t0 = Instant::now();
        let rtc_floor_atomic = Arc::new(AtomicU64::new(0));
        let factory = Arc::new(DelayBoundedBbrConfig::with_rtc_cwnd_floor(
            rtc_floor_atomic.clone(),
        ));
        let mut ctrl = *factory
            .build(t0, 1200)
            .into_any()
            .downcast::<DelayBoundedBbr>()
            .expect("DelayBoundedBbr");

        // 80ms WAN link pinned at 1 MiB cwnd via stale/inflated RTC floor.
        rtc_floor_atomic.store(DIRECT_QUIC_WAN_MAX_CWND_BYTES, Ordering::Relaxed);
        let t1 = t0 + Duration::from_millis(80);
        ctrl.handle_ack_rtt(t1, t0, 36_000, false, Duration::from_millis(80));
        assert_eq!(ctrl.effective_window(), DIRECT_QUIC_WAN_MAX_CWND_BYTES);

        // Simulate real `quinn` incremental loss reporting (`cong=28`, 12 KiB lost per event over
        // 56ms = 336 KiB lost): early 48 KiB threshold hit must NOT wipe the window or arm a
        // blocking cooldown before incremental loss reaches the 96 KiB & 70% override regime.
        let mut now = t1;
        for _ in 0..28 {
            now += Duration::from_millis(2);
            ctrl.on_congestion_event(now, t1, false, 12_000);
        }
        let expected_first = (DIRECT_QUIC_WAN_MAX_CWND_BYTES * 7) / 10;
        assert_eq!(
            ctrl.effective_window(),
            expected_first,
            "incremental 28x12KiB WAN blowout must override 1 MiB rtc_cwnd_floor exactly once per RTT"
        );

        // Even a 300 KiB clean ACK burst after cooldown must not snap `loss_cap_bytes` straight
        // back to `u64::MAX` in a single RTT on a shallow drop-tail queue.
        let t_recover = now + Duration::from_millis(200);
        ctrl.handle_ack_rtt(t_recover, now, 300_000, false, Duration::from_millis(82));
        assert!(
            ctrl.state.loss_cap_bytes() < DIRECT_QUIC_WAN_MAX_CWND_BYTES,
            "shallow-queue recovery must stay bounded below 1 MiB after one RTT: got {}",
            ctrl.state.loss_cap_bytes()
        );
    }

    #[test]
    fn compute_video_datagram_queue_cap_scales_with_cwnd_to_prevent_local_bufferbloat() {
        // Constrained WAN/5G/relay cwnd (<= 64 KiB) caps raw QUIC datagram FIFO to 3 shards
        // (3,240 B) so noq-proto's 12 KB MIN_BURST_SIZE cannot blast 10 packets back-to-back.
        assert_eq!(
            compute_video_datagram_queue_cap_bytes(4_800),
            3 * vela_protocol::RTC_MAX_DATAGRAM_BYTES
        );
        assert_eq!(
            compute_video_datagram_queue_cap_bytes(16 * 1024),
            3 * vela_protocol::RTC_MAX_DATAGRAM_BYTES
        );
        assert_eq!(
            compute_video_datagram_queue_cap_bytes(64 * 1024),
            3 * vela_protocol::RTC_MAX_DATAGRAM_BYTES
        );
        // Moderate 96 KiB cwnd allows quarter-cwnd (24 KiB) in flight.
        assert_eq!(compute_video_datagram_queue_cap_bytes(96 * 1024), 24 * 1024);
        // High-BDP LAN/5G cwnd caps cleanly at 32 KiB so FramePacer stays in control.
        assert_eq!(
            compute_video_datagram_queue_cap_bytes(256 * 1024),
            32 * 1024
        );
        // Unknown cwnd (0) falls back to the safe 32 KiB ceiling.
        assert_eq!(compute_video_datagram_queue_cap_bytes(0), 32 * 1024);
    }

    #[test]
    fn classify_direct_candidate_tier_orders_lan_tailscale_and_global_wan_fairly() {
        let lan: SocketAddr = "192.168.1.86:47890".parse().unwrap();
        let ts_v4: SocketAddr = "100.97.36.39:47890".parse().unwrap();
        let ts_v6: SocketAddr = "[fd7a:115c:a1e0::df01:242c]:47890".parse().unwrap();
        let pub_v6: SocketAddr = "[240e:36d:303:f00::1ba]:47890".parse().unwrap();

        assert_eq!(
            classify_direct_candidate_tier(lan),
            DirectCandidateTier::Lan
        );
        assert_eq!(
            classify_direct_candidate_tier(ts_v4),
            DirectCandidateTier::Tailscale
        );
        assert_eq!(
            classify_direct_candidate_tier(ts_v6),
            DirectCandidateTier::Tailscale
        );
        assert_eq!(
            classify_direct_candidate_tier(pub_v6),
            DirectCandidateTier::GlobalWan
        );

        // With Tailscale present, Tailscale gets a slight 40ms edge over global IPv6 so VPN-proxied
        // public IPv6 cannot hijack a direct Tailscale tunnel.
        let ts_delay = direct_candidate_launch_delay(DirectCandidateTier::Tailscale, true, true, 0);
        let v6_with_ts =
            direct_candidate_launch_delay(DirectCandidateTier::GlobalWan, true, true, 0);
        assert!(ts_delay < v6_with_ts);

        // Without Tailscale (zero-VPN pure 5G), global IPv6 launches at the exact same Tier 2 slot.
        let v6_no_ts =
            direct_candidate_launch_delay(DirectCandidateTier::GlobalWan, true, false, 0);
        assert_eq!(v6_no_ts, Duration::from_millis(80));
        assert_eq!(
            direct_candidate_launch_delay(DirectCandidateTier::GlobalWan, false, false, 0),
            Duration::ZERO
        );

        // DP0: When Tailscale is configured, give it 1,200ms before launching P2P so cellular
        // DERP-to-WireGuard wake-up is never aborted by an overseas P2P relay at +350ms.
        assert_eq!(
            p2p_launch_delay(true, true, false),
            Some(Duration::from_millis(1_200))
        );
        assert_eq!(
            p2p_launch_delay(true, false, false),
            Some(Duration::from_millis(350))
        );
        assert_eq!(
            p2p_launch_delay(false, false, true),
            Some(Duration::from_millis(60))
        );
        assert_eq!(p2p_launch_delay(false, false, false), None);

        // DP2: Constrained WAN cwnd (<= 64 KiB) caps QUIC 0x17 FIFO to 3 shards (3,240 B).
        assert_eq!(
            compute_video_datagram_queue_cap_bytes(16 * 1024),
            3 * vela_protocol::RTC_MAX_DATAGRAM_BYTES
        );
        assert_eq!(
            compute_video_datagram_queue_cap_bytes(64 * 1024),
            3 * vela_protocol::RTC_MAX_DATAGRAM_BYTES
        );
        assert_eq!(
            compute_video_datagram_queue_cap_bytes(256 * 1024),
            32 * 1024
        );

        // DP1: RTC reorder timeout stays >= FrameReassembler delivery deadline.
        assert!(
            compute_rtc_video_reorder_timeout(Duration::from_millis(40), Duration::from_millis(5))
                >= rtc::FrameReassembler::delivery_deadline_for_rtt_and_jitter(
                    Duration::from_millis(40),
                    Duration::from_millis(5),
                )
        );
    }

    #[test]
    fn transport_error_read_preserves_inner_connection_lost_reason() {
        let timed_out = TransportError::Read(quinn::ReadExactError::ReadError(
            quinn::ReadError::ConnectionLost(quinn::ConnectionError::TimedOut),
        ));
        let msg = timed_out.to_string();
        assert!(
            msg.contains("connection lost") && msg.contains("timed out"),
            "expected inner TimedOut detail in TransportError::Read Display, got: {msg}"
        );

        let reset = TransportError::Read(quinn::ReadExactError::ReadError(
            quinn::ReadError::ConnectionLost(quinn::ConnectionError::Reset),
        ));
        let reset_msg = reset.to_string();
        assert!(
            reset_msg.contains("connection lost") && reset_msg.contains("reset"),
            "expected inner Reset detail in TransportError::Read Display, got: {reset_msg}"
        );
    }

    #[tokio::test]
    async fn happy_eyeballs_relay_grace_yields_to_direct_and_fast_fails_when_direct_dies() {
        // 1. p2p:relay finishes first while Tailscale / Direct IPv6 is still handshaking:
        //    relay MUST hold up to grace window and yield cleanly when Direct arrives, closing relay.
        let (tx, mut rx) = mpsc::channel::<Result<(&'static str, String, String), String>>(4);
        let (_usb_tx, usb_rx) = watch::channel(true);
        let (_dir_tx, dir_rx) = watch::channel(false);
        let (_lan_tx, lan_rx) = watch::channel(true);
        let closed = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));

        let tx_bg = tx.clone();
        tokio::spawn(async move {
            let _ = tx_bg
                .send(Ok(("relay_sess", "p2p:relay:00c67c4e".into(), "fp".into())))
                .await;
            tokio::time::sleep(Duration::from_millis(60)).await;
            let _ = tx_bg
                .send(Ok((
                    "tailscale_sess",
                    "100.97.36.39:47890".into(),
                    "fp".into(),
                )))
                .await;
        });
        drop(tx);

        let closed_ref = closed.clone();
        let winner = collect_happy_eyeballs_winner(
            &mut rx,
            &usb_rx,
            &dir_rx,
            &lan_rx,
            Duration::from_millis(400),
            LAN_WINNER_GRACE,
            move |s| closed_ref.lock().unwrap().push(s),
        )
        .await
        .expect("direct winner");
        assert_eq!(winner.0, "tailscale_sess");
        assert_eq!(winner.1, "100.97.36.39:47890");
        assert_eq!(*closed.lock().unwrap(), vec!["relay_sess"]);

        // 2. When all direct candidates fail shortly after relay finishes, return relay immediately
        //    without waiting out the full 400ms grace timer.
        let (tx2, mut rx2) = mpsc::channel::<Result<(&'static str, String, String), String>>(4);
        let (_usb_tx2, usb_rx2) = watch::channel(true);
        let (dir_tx2, dir_rx2) = watch::channel(false);
        let (_lan_tx2, lan_rx2) = watch::channel(true);
        let started = Instant::now();
        tokio::spawn(async move {
            let _ = tx2
                .send(Ok(("relay_sess", "p2p:relay:00c67c4e".into(), "fp".into())))
                .await;
            tokio::time::sleep(Duration::from_millis(25)).await;
            let _ = dir_tx2.send(true);
            let _ = tx2.send(Err("direct failed".into())).await;
        });
        let winner2 = collect_happy_eyeballs_winner(
            &mut rx2,
            &usb_rx2,
            &dir_rx2,
            &lan_rx2,
            Duration::from_millis(400),
            LAN_WINNER_GRACE,
            |_| {},
        )
        .await
        .expect("relay fallback");
        assert_eq!(winner2.0, "relay_sess");
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "relay fallback must wake immediately when all direct candidates fail, elapsed={:?}",
            started.elapsed()
        );

        // 3. p2p:direct (hole-punched direct UDP) wins immediately with zero grace wait when no
        //    LAN candidate is pending.
        let (tx3, mut rx3) = mpsc::channel::<Result<(&'static str, String, String), String>>(4);
        let (_usb_tx3, usb_rx3) = watch::channel(true);
        let (_dir_tx3, dir_rx3) = watch::channel(false);
        let (_lan_tx3, lan_rx3) = watch::channel(true);
        let started3 = Instant::now();
        tx3.send(Ok((
            "p2p_direct",
            "p2p:direct:00c67c4e".into(),
            "fp".into(),
        )))
        .await
        .unwrap();
        let winner3 = collect_happy_eyeballs_winner(
            &mut rx3,
            &usb_rx3,
            &dir_rx3,
            &lan_rx3,
            Duration::from_millis(400),
            LAN_WINNER_GRACE,
            |_| {},
        )
        .await
        .expect("p2p direct winner");
        assert_eq!(winner3.0, "p2p_direct");
        assert!(started3.elapsed() < Duration::from_millis(50));
    }

    #[tokio::test]
    async fn happy_eyeballs_lan_winner_grace_yields_to_in_flight_lan_and_fast_wakes_on_lan_failure()
    {
        // 1. Tailscale finishes first while a LAN candidate is still completing ARP + mTLS:
        //    Tailscale holds up to LAN_WINNER_GRACE (150ms), yields to LAN when LAN arrives, and
        //    closes the superseded Tailscale session.
        let (tx, mut rx) = mpsc::channel::<Result<(&'static str, String, String), String>>(4);
        let (_usb_tx, usb_rx) = watch::channel(true);
        let (_dir_tx, dir_rx) = watch::channel(false);
        let (_lan_tx, lan_rx) = watch::channel(false);
        let closed = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));

        let tx_bg = tx.clone();
        tokio::spawn(async move {
            let _ = tx_bg
                .send(Ok((
                    "tailscale_sess",
                    "100.97.36.39:47890".into(),
                    "fp".into(),
                )))
                .await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = tx_bg
                .send(Ok(("lan_sess", "192.168.1.42:47890".into(), "fp".into())))
                .await;
        });
        drop(tx);

        let closed_ref = closed.clone();
        let winner = collect_happy_eyeballs_winner(
            &mut rx,
            &usb_rx,
            &dir_rx,
            &lan_rx,
            RELAY_WINNER_DIRECT_GRACE,
            LAN_WINNER_GRACE,
            move |s| closed_ref.lock().unwrap().push(s),
        )
        .await
        .expect("LAN winner");
        assert_eq!(winner.0, "lan_sess");
        assert_eq!(winner.1, "192.168.1.42:47890");
        assert_eq!(*closed.lock().unwrap(), vec!["tailscale_sess"]);

        // 2. When all LAN candidates fail early after Tailscale finishes, wake in <1ms without
        //    waiting out the full LAN_WINNER_GRACE timer.
        let (tx2, mut rx2) = mpsc::channel::<Result<(&'static str, String, String), String>>(4);
        let (_usb_tx2, usb_rx2) = watch::channel(true);
        let (_dir_tx2, dir_rx2) = watch::channel(false);
        let (lan_tx2, lan_rx2) = watch::channel(false);
        let started2 = Instant::now();
        tokio::spawn(async move {
            let _ = tx2
                .send(Ok((
                    "tailscale_sess",
                    "100.97.36.39:47890".into(),
                    "fp".into(),
                )))
                .await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = lan_tx2.send(true);
        });
        let winner2 = collect_happy_eyeballs_winner(
            &mut rx2,
            &usb_rx2,
            &dir_rx2,
            &lan_rx2,
            RELAY_WINNER_DIRECT_GRACE,
            Duration::from_millis(300),
            |_| {},
        )
        .await
        .expect("Tailscale fallback");
        assert_eq!(winner2.0, "tailscale_sess");
        assert!(
            started2.elapsed() < Duration::from_millis(120),
            "Tailscale winner must wake immediately when all LAN candidates fail, elapsed={:?}",
            started2.elapsed()
        );
    }

    #[tokio::test]
    async fn pairing_ttl_expiry_and_persist_failure_close_quic_401_without_hello_replay_or_token_leak()
     {
        let cert_dir = std::env::temp_dir().join(format!(
            "vela_quic_ttl_fault_test_{}_{}",
            std::process::id(),
            TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&cert_dir);

        let base = Instant::now();
        let elapsed_secs = Arc::new(AtomicU64::new(0));
        let clock_secs = elapsed_secs.clone();
        let clock: tls::MonotonicClock =
            Arc::new(move || base + Duration::from_secs(clock_secs.load(Ordering::SeqCst)));

        let auth = Arc::new(
            HostAuthManager::new_with_hooks(
                Some(&cert_dir),
                true,
                tls::DEFAULT_PAIRING_TOKEN_TTL,
                clock,
                Arc::new(tls::generate_pairing_token),
                tls::AuthPersistOps::real(),
            )
            .unwrap(),
        );
        let server = Arc::new(
            VelaServer::bind_with_auth_manager(
                "127.0.0.1:0".parse().unwrap(),
                Some(&cert_dir),
                auth.clone(),
            )
            .unwrap(),
        );
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let client_a = ClientIdentity::generate_ephemeral().unwrap();
        let client_b = ClientIdentity::generate_ephemeral().unwrap();
        let client_c = ClientIdentity::generate_ephemeral().unwrap();

        let hello_replayed_count = Arc::new(AtomicUsize::new(0));
        let srv = server.clone();
        let hello_replayed_srv = hello_replayed_count.clone();
        let srv_task = tokio::spawn(async move {
            while let Some(inc) = srv.accept_incoming().await {
                let hello_counter = hello_replayed_srv.clone();
                tokio::spawn(async move {
                    let Ok(session) = inc.accept().await else {
                        return;
                    };
                    while let Ok(msg) = session.recv_control().await {
                        match msg {
                            ControlMessage::Hello { .. } => {
                                hello_counter.fetch_add(1, Ordering::SeqCst);
                                let _ = session
                                    .send_control(&ControlMessage::HelloAck {
                                        protocol_version: PROTOCOL_VERSION,
                                        host_name: "TtlHost".into(),
                                        display_width: 1280,
                                        display_height: 720,
                                        scale: 2,
                                        orientation: Orientation::Landscape,
                                        active_codec: VideoCodec::Hevc,
                                    })
                                    .await;
                            }
                            ControlMessage::Ping { ts_us } => {
                                let _ = session
                                    .send_control(&ControlMessage::Pong {
                                        ts_us,
                                        rtt_us: 50,
                                        fps: 60,
                                        bitrate_kbps: 10_000,
                                    })
                                    .await;
                            }
                            _ => {}
                        }
                    }
                });
            }
        });

        // 1. Enroll Client A within TTL (t=10s).
        elapsed_secs.store(10, Ordering::SeqCst);
        let tok_a = server.active_pairing_token().unwrap();
        let (sess_a, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &client_a, Duration::from_secs(2))
                .await
                .unwrap();
        sess_a
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "ClientA".into(),
                width: 1280,
                height: 720,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: Some(tok_a),
                client_id: Some("a".into()),
            })
            .await
            .unwrap();
        let ack_a = tokio::time::timeout(Duration::from_secs(2), sess_a.recv_control())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(ack_a, ControlMessage::HelloAck { .. }));
        assert_eq!(hello_replayed_count.load(Ordering::SeqCst), 1);
        sess_a.close();

        // 2. Advance past TTL boundary (t=130s >= 10s+120s): Client B with expired token MUST be closed with 401.
        let tok_b = server.active_pairing_token().unwrap();
        elapsed_secs.store(130, Ordering::SeqCst);
        assert_eq!(server.active_pairing_token(), None);
        let (sess_b, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &client_b, Duration::from_secs(2))
                .await
                .unwrap();
        sess_b
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "ExpiredB".into(),
                width: 1280,
                height: 720,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: Some(tok_b.clone()),
                client_id: None,
            })
            .await
            .unwrap();
        let err_b = tokio::time::timeout(Duration::from_secs(2), sess_b.recv_control())
            .await
            .unwrap()
            .expect_err("expired pairing token must be closed with 401");
        assert!(
            matches!(err_b, TransportError::Unauthorized(_))
                && err_b.to_string().contains("401")
                && !err_b.to_string().contains(&tok_b),
            "expired rejection must return 401 without leaking token, got: {err_b}"
        );
        assert_eq!(hello_replayed_count.load(Ordering::SeqCst), 1);
        assert_eq!(server.authorized_peer_count(), 1);

        // 3. Manually rotate token, inject atomic rename failure -> Client C MUST get 401, zero Hello replay, zero ghost auth!
        let tok_c = server.rotate_pairing_token().unwrap();
        auth.set_persist_ops(tls::AuthPersistOps {
            write_tmp: Arc::new(|p, b| std::fs::write(p, b)),
            rename: Arc::new(|_, _| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected rename failure",
                ))
            }),
        });
        let (sess_c, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &client_c, Duration::from_secs(2))
                .await
                .unwrap();
        sess_c
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "FaultC".into(),
                width: 1280,
                height: 720,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: Some(tok_c.clone()),
                client_id: None,
            })
            .await
            .unwrap();
        let err_c = tokio::time::timeout(Duration::from_secs(2), sess_c.recv_control())
            .await
            .unwrap()
            .expect_err("persist failure must close QUIC connection with 401");
        assert!(
            matches!(err_c, TransportError::Unauthorized(_))
                && err_c.to_string().contains("401")
                && !err_c.to_string().contains(&tok_c),
            "persist failure must close with 401 and never leak token, got: {err_c}"
        );
        assert_eq!(
            hello_replayed_count.load(Ordering::SeqCst),
            1,
            "failed enrollment must NEVER replay Hello"
        );
        assert_eq!(server.authorized_peer_count(), 1);
        assert_eq!(
            server.active_pairing_token(),
            None,
            "failed enrollment must disable pairing rather than restoring old token"
        );

        // 4. Already-enrolled Client A STILL reconnects cleanly over Direct QUIC even while pairing is Disabled!
        let (reconn_a, _, _) =
            connect_direct_with_identity(addr, Some(&fp), &client_a, Duration::from_secs(2))
                .await
                .unwrap();
        reconn_a
            .send_control(&ControlMessage::Ping { ts_us: 9001 })
            .await
            .unwrap();
        let pong = tokio::time::timeout(Duration::from_secs(2), reconn_a.recv_control())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(pong, ControlMessage::Pong { ts_us: 9001, .. }));
        reconn_a.close();

        // Also confirm unified P2P identity authorization for Client A survived unchanged.
        let a_pk_hex = tls::format_fingerprint_hex(&client_a.ed25519_pubkey().unwrap());
        assert!(auth.is_authorized(&format!("p2p:{a_pk_hex}")));

        server.close();
        let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
        let _ = std::fs::remove_dir_all(&cert_dir);
    }

    #[test]
    fn reconcile_reliable_cursor_fences_delayed_settle_by_monotonic_echo_seq() {
        let make_hdr = |visible: bool, x: f32, y: f32, echo: u16| CursorUpdateHeader {
            visible,
            in_bounds: true,
            hot_x: 0,
            hot_y: 0,
            width: 0,
            height: 0,
            x_norm: x,
            y_norm: y,
            shape_hash: 1,
            img_len: 0,
            input_echo_seq: echo,
        };

        let t0 = Instant::now();

        // 1. Delayed 0x06 settle (seq=50, png empty) arriving 80ms after fresher 0x16 (seq=55)
        //    MUST preserve 0x16's (dx, dy, 55) and MUST NOT snap backward or clear pos_guard.
        let mut pos_guard = Some((t0, 0.75_f32, 0.60_f32, 55_u16));
        let mut stale_settle = make_hdr(true, 0.25, 0.20, 50);
        reconcile_reliable_cursor_with_datagram(
            &mut stale_settle,
            false,
            &mut pos_guard,
            t0 + Duration::from_millis(80),
        );
        assert_eq!(stale_settle.x_norm, 0.75);
        assert_eq!(stale_settle.y_norm, 0.60);
        assert_eq!(stale_settle.input_echo_seq, 55);
        assert!(
            pos_guard.is_some(),
            "stale 0x06 settle must keep pos_guard active until caught up"
        );

        // 2. Caught-up 0x06 settle anchor (seq=55) arriving 50ms after 0x16 (seq=55)
        //    IS accepted and clears pos_guard.
        let mut caught_up_settle = make_hdr(true, 0.78, 0.62, 55);
        reconcile_reliable_cursor_with_datagram(
            &mut caught_up_settle,
            false,
            &mut pos_guard,
            t0 + Duration::from_millis(50),
        );
        assert_eq!(caught_up_settle.x_norm, 0.78);
        assert_eq!(caught_up_settle.y_norm, 0.62);
        assert_eq!(caught_up_settle.input_echo_seq, 55);
        assert!(
            pos_guard.is_none(),
            "caught-up 0x06 settle >=45ms must clear pos_guard"
        );

        // 2b. Even a caught-up 0x06 settle (seq=55) arriving <45ms after 0x16 still preserves 0x16.
        let mut pos_guard_recent = Some((t0, 0.80_f32, 0.65_f32, 55_u16));
        let mut early_settle = make_hdr(true, 0.79, 0.64, 55);
        reconcile_reliable_cursor_with_datagram(
            &mut early_settle,
            false,
            &mut pos_guard_recent,
            t0 + Duration::from_millis(20),
        );
        assert_eq!(early_settle.x_norm, 0.80);
        assert_eq!(early_settle.y_norm, 0.65);
        assert!(pos_guard_recent.is_some());

        // 3. 0x06 with visible=false clears pos_guard immediately and is accepted untouched.
        let mut pos_guard_hide = Some((t0, 0.80_f32, 0.65_f32, 55_u16));
        let mut hidden = make_hdr(false, 0.10, 0.10, 40);
        reconcile_reliable_cursor_with_datagram(
            &mut hidden,
            false,
            &mut pos_guard_hide,
            t0 + Duration::from_millis(5),
        );
        assert!(!hidden.visible);
        assert_eq!(hidden.x_norm, 0.10);
        assert_eq!(hidden.input_echo_seq, 40);
        assert!(pos_guard_hide.is_none());

        // 4. u16 sequence wraparound (65535 -> 1):
        //    a) 0x16 at seq=1 protects against delayed 0x06 at seq=65535 even at 120ms.
        let mut pos_guard_wrap = Some((t0, 0.90_f32, 0.85_f32, 1_u16));
        let mut pre_wrap_settle = make_hdr(true, 0.30, 0.35, 65_535);
        reconcile_reliable_cursor_with_datagram(
            &mut pre_wrap_settle,
            false,
            &mut pos_guard_wrap,
            t0 + Duration::from_millis(120),
        );
        assert_eq!(pre_wrap_settle.x_norm, 0.90);
        assert_eq!(pre_wrap_settle.y_norm, 0.85);
        assert_eq!(pre_wrap_settle.input_echo_seq, 1);
        assert!(pos_guard_wrap.is_some());

        //    b) 0x06 at seq=1 arriving 60ms after 0x16 at seq=65535 IS newer and clears pos_guard.
        let mut pos_guard_wrap2 = Some((t0, 0.30_f32, 0.35_f32, 65_535_u16));
        let mut post_wrap_settle = make_hdr(true, 0.92, 0.88, 1);
        reconcile_reliable_cursor_with_datagram(
            &mut post_wrap_settle,
            false,
            &mut pos_guard_wrap2,
            t0 + Duration::from_millis(60),
        );
        assert_eq!(post_wrap_settle.x_norm, 0.92);
        assert_eq!(post_wrap_settle.y_norm, 0.88);
        assert_eq!(post_wrap_settle.input_echo_seq, 1);
        assert!(pos_guard_wrap2.is_none());

        // 5. After >1,500ms staleness cap, pos_guard expires and 0x06 is accepted.
        let mut pos_guard_expired = Some((t0, 0.90_f32, 0.85_f32, 100_u16));
        let mut late_settle = make_hdr(true, 0.40, 0.45, 50);
        reconcile_reliable_cursor_with_datagram(
            &mut late_settle,
            false,
            &mut pos_guard_expired,
            t0 + Duration::from_millis(1_501),
        );
        assert_eq!(late_settle.x_norm, 0.40);
        assert_eq!(late_settle.y_norm, 0.45);
        assert_eq!(late_settle.input_echo_seq, 50);
        assert!(pos_guard_expired.is_none());
    }

    #[tokio::test]
    async fn bounded_audio_rx_queue_drops_oldest_stale_packets_beyond_8_packets() {
        use vela_protocol::AudioCodec;

        assert_eq!(MAX_AUDIO_RX_QUEUE_PACKETS, 8);
        let (tx, rx) =
            bounded_audio_rx_channel(MAX_AUDIO_RX_QUEUE_PACKETS, MAX_AUDIO_RX_BURST_PACKETS);
        let t0 = Instant::now();

        // Simulate a 400ms consumer stall while 20 real-time audio packets (20ms cadence) arrive.
        for seq in 1..=20u32 {
            let hdr = AudioFrameHeader {
                seq,
                pts_us: u64::from(seq) * 20_000,
                codec: AudioCodec::Opus,
                sample_rate: 48_000,
                channels: 2,
            };
            tx.push_fresh_at(
                (hdr, Bytes::from(vec![seq as u8; 4])),
                t0 + Duration::from_millis(u64::from(seq) * 20),
            );
        }
        assert_eq!(
            rx.dropped_stale(),
            12,
            "12 oldest stale audio packets must be dropped to bound backlog to 8 packets (160ms)"
        );

        // Draining the queue yields strictly the 8 freshest packets (seq 13..=20) in FIFO order.
        let mut received_seqs = Vec::new();
        while let Ok((hdr, payload)) = rx.try_recv() {
            assert_eq!(payload[0], hdr.seq as u8);
            received_seqs.push(hdr.seq);
        }
        assert_eq!(received_seqs, (13..=20).collect::<Vec<u32>>());

        // Async recv wakes immediately on new push and returns None cleanly once all senders drop.
        let tx_clone = tx.clone();
        let waiter = tokio::spawn(async move {
            let first = rx.recv().await.map(|(h, _)| h.seq);
            let closed = rx.recv().await;
            (first, closed)
        });
        tokio::task::yield_now().await;
        tx_clone.push_fresh((
            AudioFrameHeader {
                seq: 21,
                pts_us: 420_000,
                codec: AudioCodec::Opus,
                sample_rate: 48_000,
                channels: 2,
            },
            Bytes::from_static(b"fresh"),
        ));
        drop(tx_clone);
        drop(tx);
        let (first, closed) = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("recv must not hang")
            .expect("task join");
        assert_eq!(first, Some(21));
        assert!(closed.is_none());
    }

    #[test]
    fn handshake_noise_tracker_classifies_initial_aead_and_rate_limits_warns_per_ip() {
        assert!(is_rfc9001_initial_aead_noise(
            "incoming P2P handshake failed: authentication failed"
        ));
        assert!(is_rfc9001_initial_aead_noise("AUTHENTICATION FAILED"));
        assert!(!is_rfc9001_initial_aead_noise("peer closed connection"));

        let mut tracker = HandshakeNoiseTracker::default();
        assert_eq!(tracker.record_initial_aead_noise("203.0.113.9"), 1);
        assert_eq!(tracker.record_initial_aead_noise("203.0.113.9"), 2);
        assert_eq!(tracker.record_initial_aead_noise("198.51.100.4"), 1);

        let t0 = Instant::now();
        assert_eq!(tracker.check_warn_rate_limit("203.0.113.9", t0), Some(0));
        // Within 60s window for same IP -> suppressed.
        assert_eq!(
            tracker.check_warn_rate_limit("203.0.113.9", t0 + Duration::from_secs(10)),
            None
        );
        assert_eq!(
            tracker.check_warn_rate_limit("203.0.113.9", t0 + Duration::from_secs(59)),
            None
        );
        // Different IP is tracked independently.
        assert_eq!(
            tracker.check_warn_rate_limit("198.51.100.4", t0 + Duration::from_secs(10)),
            Some(0)
        );
        // After 60s window expires, WARN emits again with exact suppressed count (2).
        assert_eq!(
            tracker.check_warn_rate_limit("203.0.113.9", t0 + Duration::from_secs(60)),
            Some(2)
        );
        // Rotating ephemeral source ports on the same P2P IP MUST map to the exact same per-IP key!
        let p2p_a = iroh::endpoint::IncomingAddr::Ip("203.0.113.9:50001".parse().unwrap());
        let p2p_b = iroh::endpoint::IncomingAddr::Ip("203.0.113.9:50002".parse().unwrap());
        let p2p_mapped =
            iroh::endpoint::IncomingAddr::Ip("[::ffff:203.0.113.9]:50003".parse().unwrap());
        assert_eq!(incoming_p2p_remote_key(&p2p_a), "203.0.113.9");
        assert_eq!(incoming_p2p_remote_key(&p2p_b), "203.0.113.9");
        assert_eq!(incoming_p2p_remote_key(&p2p_mapped), "203.0.113.9");
    }

    #[tokio::test]
    async fn audio_0x19_v3_gating_redundancy_1loss_recovery_and_v3_fast_input_loopback() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).expect("bind server");
        let addr = server.local_addr().expect("local_addr");
        let fp = server.fingerprint_hex().to_string();

        let accept_task = tokio::spawn(async move { server.accept().await.expect("accept") });
        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect");

        // Open stream-0 with v0.8.6 version=2 capabilities first: MUST NOT enable 0x19 datagram!
        client
            .send_control(&ControlMessage::ProtocolExtensionCapabilities {
                version: 2,
                supports_desktop_state_v2: true,
                supports_display_geometry_v2: true,
            })
            .await
            .unwrap();
        let host = accept_task.await.unwrap();
        let _ = host.recv_control().await.unwrap();
        assert_eq!(host.peer_ext_version(), 2);
        assert!(
            !host.can_send_audio_datagram(),
            "v0.8.6 peer (ext_version=2) MUST NOT receive 0x19 audio datagrams"
        );

        // Upgrade peer to v3: enables 0x19 audio datagrams!
        client
            .send_control(&ControlMessage::ProtocolExtensionCapabilities {
                version: PROTOCOL_EXTENSION_VERSION_V3,
                supports_desktop_state_v2: true,
                supports_display_geometry_v2: true,
            })
            .await
            .unwrap();
        let _ = host.recv_control().await.unwrap();
        assert_eq!(host.peer_ext_version(), 3);
        assert!(host.can_send_audio_datagram());

        // Send seq=1 via 0x19, simulate wire drop of seq=2 by sending a hand-crafted seq=3
        // datagram carrying prev_opus=seq2 payload: receiver MUST emit seq=1, seq=2 (recovered!), seq=3!
        let h1 = AudioFrameHeader {
            seq: 1,
            pts_us: 10_000,
            sample_rate: 48_000,
            channels: 2,
            codec: AudioCodec::Opus,
        };
        assert!(
            host.try_send_audio_datagram(h1, &Bytes::from_static(b"pkt1"), true)
                .unwrap()
        );
        // Directly emit seq=3 datagram with prev_opus="pkt2" (simulating seq=2 dropped in flight)
        let dg3 = AudioFrameDatagram {
            seq: 3,
            pts_us: 30_000,
            sample_rate_khz: 48,
            channels: 2,
            flags: AUDIO_DGRAM_FLAG_FRAME_10MS,
            curr_opus: Bytes::from_static(b"pkt3"),
            prev_opus: Bytes::from_static(b"pkt2"),
        };
        let mut wire3 = BytesMut::new();
        dg3.encode(&mut wire3).unwrap();
        host.conn.send_datagram(wire3.freeze()).unwrap();

        let mut got = Vec::new();
        for _ in 0..3 {
            match tokio::time::timeout(Duration::from_secs(2), client.recv_media())
                .await
                .expect("recv audio timeout")
                .expect("recv audio")
            {
                ReceivedMedia::Audio { header, payload } => {
                    got.push((header.seq, header.pts_us, payload));
                }
                other => panic!("expected Audio, got {other:?}"),
            }
        }
        assert_eq!(
            got,
            vec![
                (1, 10_000, Bytes::from_static(b"pkt1")),
                (2, 20_000, Bytes::from_static(b"pkt2")),
                (3, 30_000, Bytes::from_static(b"pkt3")),
            ],
            "0x19 redundancy must recover 1-packet drop in exact sequence and 10ms PTS order"
        );

        // Verify FastInputOp::PointerButton (6) and Key (7) are strictly gated on peer_ext_version >= 3:
        // 1. While host advertises v0.8.6 version=2, client MUST fall back to Stream-0 ControlMessage::Input!
        let btn_pkt = FastInputPacket::pointer_button(
            0.4,
            0.6,
            vela_protocol::MouseButton::Left,
            true,
            false,
        );
        let key_pkt = FastInputPacket::key(0x31, 0x0012_0004, true);
        host.send_control(&ControlMessage::ProtocolExtensionCapabilities {
            version: 2,
            supports_desktop_state_v2: true,
            supports_display_geometry_v2: true,
        })
        .await
        .unwrap();
        let _ = client.recv_control().await.unwrap();
        assert!(!client.supports_fast_input_v3());
        client.send_fast_input(btn_pkt).await.unwrap();
        client.send_fast_input(key_pkt).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), host.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::Input(btn_pkt.decode_pointer_button().unwrap())
        );
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), host.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::Input(key_pkt.decode_key().unwrap())
        );

        // Defense-in-depth: `ClientMediaTelemetry` (discriminant 66) MUST be silently dropped
        // without error or wire emission while peer is v0.8.6 (`peer_ext_version == 2`).
        let telemetry = ControlMessage::ClientMediaTelemetry {
            ndk_decoder_active: true,
            ultra_low_latency_active: true,
            feeder_queue_depth: 1,
            playout_delay_ms_x10: 12,
            decode_time_us_p95: 2500,
            rendered_fps: 120,
            aaudio_direct_bound: true,
            aaudio_exclusive: true,
            aaudio_ring_ms_x10: 90,
            aaudio_underruns: 0,
            pointer_delta_dgram_sent: 64,
            pointer_delta_stream_sent: 1,
        };
        client.send_control(&telemetry).await.unwrap();
        let sentinel_ping = ControlMessage::Ping { ts_us: 42_424 };
        client.send_control(&sentinel_ping).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), host.recv_control())
                .await
                .unwrap()
                .unwrap(),
            sentinel_ping,
            "v2 peer must never receive ClientMediaTelemetry over Stream 0"
        );

        // 2. Once host advertises ext_v3, PointerButton (6), Key (7), and ClientMediaTelemetry
        //    deliver cleanly!
        host.send_control(&ControlMessage::ProtocolExtensionCapabilities {
            version: PROTOCOL_EXTENSION_VERSION_V3,
            supports_desktop_state_v2: true,
            supports_display_geometry_v2: true,
        })
        .await
        .unwrap();
        let _ = client.recv_control().await.unwrap();
        assert!(client.supports_fast_input_v3());
        client.send_control(&telemetry).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), host.recv_control())
                .await
                .unwrap()
                .unwrap(),
            telemetry,
            "v3 peer must receive ClientMediaTelemetry cleanly"
        );
        client.send_fast_input(btn_pkt).await.unwrap();
        client.send_fast_input(key_pkt).await.unwrap();
        let rx_btn = tokio::time::timeout(Duration::from_secs(2), host.recv_fast_input())
            .await
            .unwrap()
            .unwrap();
        let rx_key = tokio::time::timeout(Duration::from_secs(2), host.recv_fast_input())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            rx_btn.decode_pointer_button(),
            btn_pkt.decode_pointer_button()
        );
        assert_eq!(rx_key.decode_key(), key_pkt.decode_key());
    }

    #[test]
    fn gamepad_rx_gen_state_dedups_dual_path_preserves_quick_taps_and_survives_wraparound() {
        let mut st = GamepadRxGenState::default();

        // 1. V4 dual-path edge gen=1 arrives via 0x15 first (0ms HOL), then steady analog stick
        //    at gen=1, then delayed reliable 0x05 backup for gen=1 MUST be dropped!
        assert!(st.accept(1, false), "first speculative 0x15 edge accepted");
        assert!(st.accept(1, false), "steady 0x15 analog at gen=1 accepted");
        assert!(
            !st.accept(1, true),
            "delayed 0x05 backup for already-applied gen=1 must be dropped"
        );

        // 2. Quick tap: A Down (gen=2, UDP dropped) -> A Up (gen=3, UDP arrives first).
        //    Non-contiguous 0x15 (diff=2) MUST be rejected so reliable 0x05 delivers A Down -> A Up!
        assert!(
            !st.accept(3, false),
            "non-contiguous 0x15 (gen=3 while applied=1) must not swallow dropped A Down"
        );
        assert!(st.accept(2, true), "reliable 0x05 delivers A Down (gen=2)");
        assert!(st.accept(3, true), "reliable 0x05 delivers A Up (gen=3)");
        assert!(
            !st.accept(2, false),
            "stale delayed 0x15 (gen=2) after gen=3 must be dropped"
        );

        // 3. 14 contiguous speculative 0x15 edges ahead of stalled 0x05 succeed; 15th holds off
        //    until 0x05 drains so 4-bit wraparound can never alias!
        for i in 1u8..=14 {
            let g = (3u8.wrapping_add(i)) & 0x0F;
            assert!(
                st.accept(g, false),
                "speculative lead {i}/14 (gen={g}) must be accepted"
            );
        }
        let blocked_g = (3u8.wrapping_add(15)) & 0x0F;
        assert!(
            !st.accept(blocked_g, false),
            "15th speculative lead must hold off to prevent 4-bit wraparound aliasing"
        );
        // Reliable 0x05 catches up all 14 already-applied edges (dropped as duplicates), then
        // delivers the 15th edge cleanly and unblocks future wraparound generations!
        for i in 1u8..=14 {
            let g = (3u8.wrapping_add(i)) & 0x0F;
            assert!(
                !st.accept(g, true),
                "caught-up 0x05 duplicate {i}/14 (gen={g}) must be dropped"
            );
        }
        assert!(
            st.accept(blocked_g, true),
            "15th edge arrives reliably on 0x05 once caught up"
        );
        // Continue past 20+ additional generations across multiple 4-bit wraparounds.
        let mut cur = blocked_g;
        for _ in 0..24 {
            cur = cur.wrapping_add(1) & 0x0F;
            assert!(st.accept(cur, false));
            assert!(!st.accept(cur, true));
        }

        // 4. Datagrams-disabled fallback: steady analog on 0x05 with unchanged gen (step=0) passes
        //    when reliable_gen == applied_gen, but is dropped if a speculative edge is ahead.
        assert!(
            st.accept(cur, true),
            "step=0 0x05 fallback accepted when caught up"
        );
        let next = cur.wrapping_add(1) & 0x0F;
        assert!(st.accept(next, false));
        assert!(
            !st.accept(cur, true),
            "step=0 0x05 fallback dropped when speculative 0x15 edge is already ahead"
        );
    }

    #[tokio::test]
    async fn audio_0x19_burst_loss_recovers_prev_opus_and_v4_gamepad_dual_path_dedups_loopback() {
        use vela_protocol::{GAMEPAD_BTN_EAST, GAMEPAD_BTN_SOUTH, GamepadState};

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).expect("bind server");
        let addr = server.local_addr().expect("local_addr");
        let fp = server.fingerprint_hex().to_string();

        let accept_task = tokio::spawn(async move { server.accept().await.expect("accept") });
        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect");

        // Negotiate ext_v4 on both directions
        client
            .send_control(&ControlMessage::ProtocolExtensionCapabilities {
                version: PROTOCOL_EXTENSION_VERSION_V4,
                supports_desktop_state_v2: true,
                supports_display_geometry_v2: true,
            })
            .await
            .unwrap();
        let host = accept_task.await.unwrap();
        let _ = host.recv_control().await.unwrap();
        host.send_control(&ControlMessage::ProtocolExtensionCapabilities {
            version: PROTOCOL_EXTENSION_VERSION_V4,
            supports_desktop_state_v2: true,
            supports_display_geometry_v2: true,
        })
        .await
        .unwrap();
        let _ = client.recv_control().await.unwrap();
        assert!(client.supports_gamepad_dual_path_v4());
        assert!(host.supports_gamepad_dual_path_v4());

        // 1. Audio 0x19 2-packet burst drop (seq=1 arrives, seq=2 & seq=3 dropped, seq=4 arrives
        //    with prev_opus=pkt3): receiver MUST still recover seq=3 ahead of seq=4!
        let h1 = AudioFrameHeader {
            seq: 1,
            pts_us: 10_000,
            sample_rate: 48_000,
            channels: 2,
            codec: AudioCodec::Opus,
        };
        assert!(
            host.try_send_audio_datagram(h1, &Bytes::from_static(b"pkt1"), true)
                .unwrap()
        );
        let dg4 = AudioFrameDatagram {
            seq: 4,
            pts_us: 40_000,
            sample_rate_khz: 48,
            channels: 2,
            flags: AUDIO_DGRAM_FLAG_FRAME_10MS,
            curr_opus: Bytes::from_static(b"pkt4"),
            prev_opus: Bytes::from_static(b"pkt3"),
        };
        let mut wire4 = BytesMut::new();
        dg4.encode(&mut wire4).unwrap();
        host.conn.send_datagram(wire4.freeze()).unwrap();

        let mut got_audio = Vec::new();
        for _ in 0..3 {
            match tokio::time::timeout(Duration::from_secs(2), client.recv_media())
                .await
                .expect("recv audio timeout")
                .expect("recv audio")
            {
                ReceivedMedia::Audio { header, payload } => {
                    got_audio.push((header.seq, header.pts_us, payload));
                }
                other => panic!("expected Audio, got {other:?}"),
            }
        }
        assert_eq!(
            got_audio,
            vec![
                (1, 10_000, Bytes::from_static(b"pkt1")),
                (3, 30_000, Bytes::from_static(b"pkt3")),
                (4, 40_000, Bytes::from_static(b"pkt4")),
            ],
            "0x19 burst loss (gap=3) must still recover seq-1 (prev_opus) ahead of curr_opus"
        );

        // 2. Gamepad v4 dual-path: button edge sends BOTH speculative 0x15 + reliable 0x05,
        //    and receiver emits EXACTLY ONCE (no duplicate, no stale overwrite by 0x05)!
        let dgram_seq_before = *client
            .fast_input_dgram_seq
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let press_a = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH,
            lx: 0.25,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 255,
        };
        let drag_a = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH,
            lx: 0.85,
            ly: -0.25,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 255,
        };
        let press_b = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH | GAMEPAD_BTN_EAST,
            lx: 0.85,
            ly: -0.25,
            rx: 0.0,
            ry: 0.0,
            lt: 0,
            rt: 255,
        };
        client
            .send_fast_input(press_a.to_fast_packet(true))
            .await
            .unwrap();
        client
            .send_fast_input(drag_a.to_fast_packet(false))
            .await
            .unwrap();
        client
            .send_fast_input(press_b.to_fast_packet(false))
            .await
            .unwrap();
        let dgram_seq_after = *client
            .fast_input_dgram_seq
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            dgram_seq_after - dgram_seq_before,
            3,
            "ext_v4 must send speculative 0x15 datagrams for both reliable edges + steady analog"
        );

        let r1 = GamepadState::from_fast_packet(
            &tokio::time::timeout(Duration::from_secs(2), host.recv_fast_input())
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        let r2 = GamepadState::from_fast_packet(
            &tokio::time::timeout(Duration::from_secs(2), host.recv_fast_input())
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        let r3 = GamepadState::from_fast_packet(
            &tokio::time::timeout(Duration::from_secs(2), host.recv_fast_input())
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(r1, press_a);
        assert_eq!(r2, drag_a);
        assert_eq!(r3, press_b);
        // Ensure zero duplicate 0x05 packets leak through after r3
        assert!(
            tokio::time::timeout(Duration::from_millis(60), host.recv_fast_input())
                .await
                .is_err(),
            "reliable 0x05 backups must be deduplicated cleanly on receiver"
        );
    }
}
