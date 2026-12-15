//! QUIC Stream-per-Frame transport with:
//! - QUIC RFC 9000 1200B minimum UDP payload floor with PMTUD disabled (prevents probing >1200B over 1280B IPv6/VPN paths)
//! - TLS 1.3 certificate SHA-256 fingerprint pinning (with TOFU first-pair support)
//! - Happy Eyeballs concurrent LAN / Tailscale / pure-Rust `iroh` P2P endpoint racing
//! - GOP-epoch fenced Stream-per-Frame video sender/receiver (zero broken reference chains)
//! - RTT-gradient adaptive bitrate controller (ABR)

pub mod abr;
pub mod p2p;
pub mod tls;
pub mod usb_bridge;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use quinn::{Endpoint, EndpointConfig, IdleTimeout, TransportConfig};
use sha2::{Digest, Sha256};
use socket2::{Domain, Protocol, Socket, Type};
use thiserror::Error;
use tokio::sync::{Mutex, Notify, mpsc, watch};
use vela_protocol::{
    AssetFrameHeader, AudioFrameHeader, BIDI_STREAM_FILE_TRANSFER, ControlMessage,
    CursorPositionDatagram, CursorUpdateHeader, DatagramKind, FastInputDatagram, FastInputOp,
    FastInputPacket, FileStreamHeader, GAMEPAD_FLAG_RELIABLE_EDGE, GAMEPAD_FLAG_SLOT_MASK,
    GAMEPAD_MAX_SLOTS, MAX_CONTROL_MSG_BYTES, QUIC_RFC9000_MIN_UDP_PAYLOAD, StillFrameHeader,
    UniStreamKind, VideoFrameHeader, decode_control, encode_control,
};

pub use abr::{AbrAction, AbrController, TransportStatsSample};
pub use p2p::VELA_P2P_ALPN;
pub use tls::{
    AuthorizedClientRecord, AuthorizedClientsStore, ClientIdentity, HostAuthManager, HostIdentity,
    client_identity_dir, default_client_identity, format_fingerprint_hex, parse_fingerprint_hex,
    set_client_identity_dir, sha256_fingerprint,
};
pub use usb_bridge::{
    DEFAULT_USB_BRIDGE_PORT, MAX_USB_BRIDGE_PACKET_BYTES, UsbBridgeClient, UsbBridgeServer,
};

/// Max time a reference P-frame stream may remain queued before triggering a new GOP IDR.
pub const REF_FRAME_STALL_MS: u64 = 200;
/// Min/max size- and RTT-aware transmission budget for large IDR keyframes before flagging a stall
/// or aborting an actively draining prior IDR with `RESET_STREAM(1)`.
pub const IDR_FRAME_STALL_MIN_MS: u64 = 600;
pub const IDR_FRAME_STALL_MAX_MS: u64 = 1_800;
const IDR_MIN_DRAIN_BYTES_PER_SEC: u64 = 150_000;
/// Max time a disposable non-reference video frame may remain queued before being reset.
pub const DISPOSABLE_FRAME_STALL_MS: u64 = 80;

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
/// Minimum & maximum reorder gap timeout for unconfirmed/reference video frames.
/// Confirmed disposable drops skip in 0ms via `disposable_skip_rx`; reference frames are
/// allowed `3 * RTT` clamped to `[80ms, 200ms]` so normal 1-RTT QUIC retransmissions on
/// Wi-Fi/5G/Tailscale heal cleanly without triggering false IDR freeze spirals.
pub const VIDEO_REORDER_TIMEOUT_MIN: Duration = Duration::from_millis(80);
pub const VIDEO_REORDER_TIMEOUT_MAX: Duration = Duration::from_millis(200);
pub const VIDEO_REORDER_TIMEOUT: Duration = VIDEO_REORDER_TIMEOUT_MIN;

pub fn compute_video_reorder_timeout(rtt: Duration) -> Duration {
    rtt.saturating_mul(3)
        .clamp(VIDEO_REORDER_TIMEOUT_MIN, VIDEO_REORDER_TIMEOUT_MAX)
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
    #[error("QUIC read error: {0}")]
    Read(#[from] quinn::ReadExactError),
    #[error("protocol error: {0}")]
    Protocol(#[from] vela_protocol::ProtocolError),
    #[error("file transfer error: {0}")]
    FileTransfer(String),
    #[error("P2P transport error: {0}")]
    P2p(String),
    #[error("all candidate endpoints failed: {0}")]
    AllEndpointsFailed(String),
    #[error("connection closed")]
    Closed,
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
        match self {
            Self::Direct { conn, .. } => {
                let p = conn.stats().path;
                (p.lost_packets, p.sent_packets, None, p.congestion_events)
            }
            Self::P2p { conn, .. } => p2p::p2p_selected_path_stats(conn),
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
            return Ok((sock.into(), true));
        }
    }
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    let bind_v4 = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
    sock.bind(&bind_v4.into())?;
    Ok((sock.into(), false))
}

fn build_transport_config() -> Arc<TransportConfig> {
    let mut cfg = TransportConfig::default();
    cfg.initial_mtu(QUIC_RFC9000_MIN_UDP_PAYLOAD);
    cfg.min_mtu(QUIC_RFC9000_MIN_UDP_PAYLOAD);
    cfg.mtu_discovery_config(None);
    cfg.congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default()));
    cfg.initial_rtt(Duration::from_millis(15));
    cfg.keep_alive_interval(Some(Duration::from_secs(5)));
    if let Ok(timeout) = IdleTimeout::try_from(Duration::from_secs(20)) {
        cfg.max_idle_timeout(Some(timeout));
    }
    cfg.datagram_receive_buffer_size(Some(64 * 1024));
    cfg.datagram_send_buffer_size(64 * 1024);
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
}

async fn accept_incoming_pair(
    endpoint: &Endpoint,
    p2p_endpoint: Option<&iroh::Endpoint>,
    auth: &Arc<HostAuthManager>,
    active_connections: &Arc<std::sync::Mutex<Vec<ActiveServerConnection>>>,
) -> Option<IncomingClient> {
    let auth = auth.clone();
    let active_connections = active_connections.clone();
    if let Some(p2p_ep) = p2p_endpoint {
        tokio::select! {
            direct = endpoint.accept() => direct.map(|inc| IncomingClient {
                kind: IncomingKind::Direct(inc),
                auth,
                active_connections,
            }),
            p2p_inc = p2p_ep.accept() => match p2p_inc {
                Some(inc) => Some(IncomingClient {
                    kind: IncomingKind::P2p(inc),
                    auth,
                    active_connections,
                }),
                None => endpoint.accept().await.map(|inc| IncomingClient {
                    kind: IncomingKind::Direct(inc),
                    auth,
                    active_connections,
                }),
            },
        }
    } else {
        endpoint.accept().await.map(|inc| IncomingClient {
            kind: IncomingKind::Direct(inc),
            auth,
            active_connections,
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
}

impl IncomingClient {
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
                let c = tokio::time::timeout(Duration::from_secs(10), inc)
                    .await
                    .map_err(|_| TransportError::P2p("incoming P2P handshake timed out".into()))?
                    .map_err(|e| {
                        TransportError::P2p(format!("incoming P2P handshake failed: {e}"))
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
                    } => self.auth.verify_token_and_enroll_with_pubkey(
                        peer_id,
                        peer_ed25519_pubkey.as_deref(),
                        token,
                        client_id.clone(),
                        Some(client_name.clone()),
                    )?,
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

        Ok(VelaSession::new(
            conn,
            ctrl_send,
            ctrl_reader.into_inner(),
            prefetched_control,
            peer_auth_id,
        ))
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
        tls::install_crypto_provider();
        let identity = match cert_dir {
            Some(dir) => HostIdentity::load_or_generate(dir)?,
            None => HostIdentity::generate_ephemeral()?,
        };
        let auth = Arc::new(HostAuthManager::new(cert_dir, auth_enforced)?);
        let mut server_config = tls::build_server_config(&identity)?;
        server_config.transport_config(build_transport_config());

        let endpoint = Endpoint::server(server_config, bind_addr)?;
        let usb_bridge = endpoint.local_addr().ok().and_then(|udp_addr| {
            // Production servers (non-zero port) bind DEFAULT_USB_BRIDGE_PORT (47891) best-effort;
            // ephemeral test servers (port 0) bind an ephemeral loopback port to avoid collisions.
            let tcp_port = if bind_addr.port() == 0 {
                0
            } else {
                DEFAULT_USB_BRIDGE_PORT
            };
            UsbBridgeServer::bind(tcp_port, udp_addr).ok()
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
            match p2p::bind_p2p_server(cert_dir, custom_relay_url).await {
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

    /// Returns the next raw incoming QUIC connection immediately without blocking on handshake.
    /// Races both direct `quinn` and `iroh` P2P endpoints when P2P is enabled.
    /// Returns `None` only when the server endpoint itself has been closed.
    pub async fn accept_incoming(&self) -> Option<IncomingClient> {
        accept_incoming_pair(
            &self.endpoint,
            self.p2p_endpoint.as_ref(),
            &self.auth,
            &self.active_connections,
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

        let pump_handle = tokio::spawn(async move {
            let sem = Arc::new(tokio::sync::Semaphore::new(
                MAX_CONCURRENT_PREAUTH_HANDSHAKES,
            ));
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
                tokio::spawn(async move {
                    let _permit = permit;
                    let n = task_shutdown.notified();
                    tokio::pin!(n);
                    n.as_mut().enable();
                    if task_closed.load(Ordering::Acquire) {
                        return;
                    }
                    let session = tokio::select! {
                        biased;
                        _ = n.as_mut() => return,
                        res = incoming.accept() => match res {
                            Ok(s) => s,
                            Err(err) => {
                                tracing::warn!("Incoming connection rejected/failed during handshake: {err}");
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

    pub fn close(&self) {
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
        if let Some(bridge) = &self.usb_bridge {
            bridge.close();
        }
        self.active_connections
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.endpoint.close(0u32.into(), b"server shutdown");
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

/// Configurable Happy Eyeballs concurrent QUIC race with explicit [`UsbTransportPriority`]:
/// - [`UsbTransportPriority::PreferUsb`]: dial USB ADB at `t = 0ms`; `<1ms` `ECONNREFUSED` wakes
///   LAN (`+60ms` cap), Tailscale (`+140ms..260ms`), and P2P (`+350ms`, waking early once both
///   USB and all direct candidates fail).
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
    let mut handles = Vec::with_capacity(total_attempts);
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
        handles.push(tokio::spawn(async move {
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
        }));
    }

    for (idx, &addr) in candidates.iter().enumerate() {
        let tx = tx.clone();
        let remaining_direct = remaining_direct.clone();
        let direct_failed_tx = direct_failed_tx.clone();
        let mut usb_failed_rx = usb_failed_rx.clone();
        handles.push(tokio::spawn(async move {
            if idx == 0 {
                if usb_priority == UsbTransportPriority::PreferUsb && use_usb {
                    // Give USB ADB a 60ms head start; unplugged <1ms ECONNREFUSED wakes LAN immediately.
                    tokio::select! {
                        biased;
                        _ = usb_failed_rx.wait_for(|&done| done) => {}
                        _ = tokio::time::sleep(Duration::from_millis(60)) => {}
                    }
                }
            } else {
                // Tier 2: Tailscale / secondary IPs start at +140ms..260ms.
                let delay_ms = (140 + 30 * (idx as u64 - 1)).min(260);
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            let res = connect_single(addr, pinned, connect_timeout).await;
            match res {
                Ok((sess, a, fp)) => {
                    let _ = tx.send(Ok((sess, a.to_string(), fp))).await;
                }
                Err(e) => {
                    if remaining_direct.fetch_sub(1, Ordering::AcqRel) == 1 {
                        let _ = direct_failed_tx.send(true);
                    }
                    let _ = tx.send(Err(format!("{addr}: {e}"))).await;
                }
            }
        }));
    }

    if let Some(p2p_id) = p2p_id_owned
        && use_p2p
    {
        let tx = tx.clone();
        let has_direct = !candidates.is_empty();
        let mut usb_failed_rx = usb_failed_rx.clone();
        let mut direct_failed_rx = direct_failed_rx.clone();
        handles.push(tokio::spawn(async move {
            if has_direct {
                // Tier 3: P2P starts at +350ms, waking early once BOTH USB and all direct
                // candidates have failed.
                let all_higher_failed = async {
                    let _ = usb_failed_rx.wait_for(|&done| done).await;
                    let _ = direct_failed_rx.wait_for(|&done| done).await;
                };
                tokio::select! {
                    biased;
                    _ = all_higher_failed => {}
                    _ = tokio::time::sleep(Duration::from_millis(350)) => {}
                }
            } else if use_usb {
                // Empty LAN candidates: give USB-C wired bridge at most 60ms (wakes <1ms on ECONNREFUSED).
                tokio::select! {
                    biased;
                    _ = usb_failed_rx.wait_for(|&done| done) => {}
                    _ = tokio::time::sleep(Duration::from_millis(60)) => {}
                }
            }
            let res = connect_single_p2p(&p2p_id, relay_owned.as_deref(), connect_timeout).await;
            let _ = tx
                .send(res.map_err(|e| format!("p2p({p2p_id}): {e}")))
                .await;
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
    // Keep watch senders alive until the race completes so receivers only wake on explicit `true`.
    drop((usb_failed_tx, direct_failed_tx));
    Err(TransportError::AllEndpointsFailed(errors.join("; ")))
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
    // Bind a dual-stack `[::]:0` socket (`IPV6_V6ONLY = false`) with transparent IPv4 fallback so
    // one QUIC endpoint can migrate cleanly across IPv4 Wi-Fi and IPv6 5G cellular.
    let (udp_sock, is_dual_stack_v6) = create_client_udp_socket(true)?;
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
    client_config.transport_config(build_transport_config());
    endpoint.set_default_client_config(client_config);

    let dial_addr = match (is_dual_stack_v6, addr) {
        (true, SocketAddr::V4(v4)) => {
            SocketAddr::V6(SocketAddrV6::new(v4.ip().to_ipv6_mapped(), v4.port(), 0, 0))
        }
        _ => addr,
    };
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
        VelaSession::new(qconn, ctrl_send, ctrl_recv, None, peer_auth_id),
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

        // Pass 2: prune stalled disposable frames (80ms) and detect genuine stalls:
        // - In-flight IDRs use `compute_idr_stall_budget_ms(rtt, payload_bytes)` ([600ms, 1800ms]).
        // - Reference P-frames use `REF_FRAME_STALL_MS` (200ms), excluding wait time spent queued
        //   behind their own GOP's actively draining IDR.
        // Requests at most ONE new IDR per GOP (including GOP 0) instead of cascading drops.
        let mut saw_ref_stall = false;
        let idr_finished_at = self.active_gop_idr_finished_at;
        self.in_flight.retain(|item| {
            let age_ms = now.duration_since(item.started_at).as_millis() as u64;
            if item.is_disposable && age_ms > DISPOSABLE_FRAME_STALL_MS {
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
                if ref_age_ms > REF_FRAME_STALL_MS {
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

    fn finish(&mut self) {
        if let Some(mut s) = self.0.take() {
            s.finish();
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
    /// Out-of-order frames belonging strictly to `self.latest_gop`.
    buffered: BTreeMap<u32, (VideoFrameHeader, Bytes)>,
    /// Early non-keyframe deltas from future GOPs (`gop_id > self.latest_gop`).
    future_gop_buffered: BTreeMap<(u32, u32), (VideoFrameHeader, Bytes)>,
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

    fn refresh_gap_timer(&mut self, now: Instant) {
        if self.buffered.is_empty() {
            self.gap_started_at = None;
        } else if self.gap_started_at.is_none() {
            self.gap_started_at = Some(now);
        }
    }

    fn mark_disposable_dropped(&mut self, gop_id: u32, frame_id: u32) {
        if gop_id < self.latest_gop {
            return;
        }
        if self.dropped_disposable.len() >= 256 {
            self.dropped_disposable.pop_first();
        }
        self.dropped_disposable.insert((gop_id, frame_id));
        if gop_id == self.latest_gop {
            self.advance_over_dropped_disposable();
        }
    }

    fn pop_ready(&mut self) -> Option<(VideoFrameHeader, Bytes)> {
        self.advance_over_dropped_disposable();
        let expected = self.next_expected_frame?;
        let ready = self.buffered.remove(&expected)?;
        self.next_expected_frame = Some(expected.wrapping_add(1));
        self.advance_over_dropped_disposable();
        if self.buffered.is_empty() {
            self.gap_started_at = None;
        }
        Some(ready)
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
        let (fid, item) = self.buffered.pop_first()?;
        self.next_expected_frame = Some(fid.wrapping_add(1));
        self.advance_over_dropped_disposable();
        self.gap_started_at = if self.buffered.is_empty() {
            None
        } else {
            Some(now)
        };
        Some(item)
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
                    if self.buffered.is_empty() {
                        self.gap_started_at = None;
                    }
                    return Some((header, payload));
                }
                Some(expected) if header.frame_id < expected => {
                    return None;
                }
                Some(_) => {}
            }

            // Out-of-order P-frame within the current GOP (`self.latest_gop`).
            self.buffered.insert(header.frame_id, (header, payload));
            self.refresh_gap_timer(now);
            if self.buffered.len() > MAX_VIDEO_REORDER_FRAMES
                && let Some((fid, item)) = self.buffered.pop_first()
            {
                self.next_expected_frame = Some(fid.wrapping_add(1));
                self.advance_over_dropped_disposable();
                self.gap_started_at = if self.buffered.is_empty() {
                    None
                } else {
                    Some(now)
                };
                return Some(item);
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
            e.insert((header, payload));
            return None;
        }
        if self.future_gop_buffered.len() >= MAX_VIDEO_REORDER_FRAMES {
            if let Some(&(min_gop, _)) = self.future_gop_buffered.keys().next() {
                if min_gop < header.gop_id {
                    self.future_gop_buffered.pop_first();
                    self.future_gop_buffered.insert(key, (header, payload));
                } else if let Some(&max_key) = self.future_gop_buffered.keys().next_back()
                    && key < max_key
                {
                    self.future_gop_buffered.pop_last();
                    self.future_gop_buffered.insert(key, (header, payload));
                }
            }
            return None;
        }
        self.future_gop_buffered.insert(key, (header, payload));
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

struct MediaReceivers {
    audio_rx: mpsc::Receiver<(AudioFrameHeader, Bytes)>,
    video_rx: mpsc::Receiver<(VideoFrameHeader, Bytes)>,
    still_rx: mpsc::Receiver<(StillFrameHeader, Bytes)>,
    disposable_skip_rx: mpsc::Receiver<(u32, u32)>,
    audio_open: bool,
    video_open: bool,
    still_open: bool,
    disposable_skip_open: bool,
}

/// Active bidirectional QUIC session (shared symmetric API for Mac Host and Android Client,
/// unified transparently across USB-C wired bridge, direct `quinn` QUIC, and `iroh` P2P).
pub struct VelaSession {
    conn: QuicConn,
    peer_auth_id: Option<String>,
    prefetched_control: Mutex<Option<ControlMessage>>,
    ctrl_send: Mutex<QuicSendStream>,
    ctrl_recv: Mutex<ControlFrameReader>,
    fast_input_send: Mutex<Option<QuicSendStream>>,
    cursor_send: Mutex<Option<QuicSendStream>>,
    fast_input_dgram_seq: AtomicU32,
    cursor_dgram_seq: AtomicU32,
    last_stylus_flags: std::sync::Mutex<Option<u8>>,
    last_gamepad_buttons: std::sync::Mutex<[Option<u16>; GAMEPAD_MAX_SLOTS as usize]>,
    last_cursor_state: std::sync::Mutex<Option<(bool, u64)>>,
    congestion_tracker: std::sync::Mutex<p2p::MonotonicCongestionAccumulator>,
    send_video_state: Mutex<SendVideoState>,
    recv_video_order: Mutex<VideoReorderBuffer>,
    skipped_disposable_ids: std::sync::Mutex<Vec<(u32, u32)>>,
    latest_video_gop: Arc<AtomicU32>,
    media_rx: Mutex<MediaReceivers>,
    fast_input_rx: Mutex<mpsc::Receiver<FastInputPacket>>,
    cursor_rx: Mutex<mpsc::Receiver<(CursorUpdateHeader, Bytes)>>,
    asset_rx: Mutex<mpsc::Receiver<(AssetFrameHeader, Bytes)>>,
    client_audio_rx: Mutex<mpsc::Receiver<(AudioFrameHeader, Bytes)>>,
    file_authorizer: std::sync::Mutex<Option<FileTransferAuthorizer>>,
    demux_task: tokio::task::AbortHandle,
    dgram_task: tokio::task::AbortHandle,
    usb_eof_task: Option<tokio::task::AbortHandle>,
    _usb_bridge: Option<UsbBridgeClient>,
}

impl Drop for VelaSession {
    fn drop(&mut self) {
        self.demux_task.abort();
        self.dgram_task.abort();
        if let Some(h) = self.usb_eof_task.take() {
            h.abort();
        }
        self.conn.close();
    }
}

impl VelaSession {
    fn new(
        conn: QuicConn,
        ctrl_send: QuicSendStream,
        ctrl_recv: QuicRecvStream,
        prefetched_control: Option<ControlMessage>,
        peer_auth_id: Option<String>,
    ) -> Self {
        // Keep Stream 0 control (clicks, key events, Ping/Pong) strictly above video & file transfer
        // and just below real-time audio (`i32::MAX`).
        ctrl_send.set_priority(i32::MAX - 1);
        let (audio_tx, audio_rx) = mpsc::channel(64);
        let (video_tx, video_rx) = mpsc::channel(32);
        let (still_tx, still_rx) = mpsc::channel(8);
        let (disposable_skip_tx, disposable_skip_rx) = mpsc::channel(64);
        let (fast_input_tx, fast_input_rx) = mpsc::channel(256);
        let (cursor_tx, cursor_rx) = mpsc::channel(64);
        let (asset_tx, asset_rx) = mpsc::channel(16);
        let (client_audio_tx, client_audio_rx) = mpsc::channel(64);
        let latest_video_gop = Arc::new(AtomicU32::new(0));

        // Single concurrent uni-stream accept/demux loop: immediately spawns lightweight readers
        // per incoming uni-stream so a 200KB video IDR NEVER delays 20ms Opus audio (0x03/0x08),
        // CursorUpdate (0x06), FastInput (0x05), or low-priority BinaryAsset (0x07).
        let demux_conn = conn.clone();
        let demux_latest_gop = latest_video_gop.clone();
        let uni_fast_input_tx = fast_input_tx.clone();
        let uni_cursor_tx = cursor_tx.clone();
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
                let asset_tx = asset_tx.clone();
                let client_audio_tx = client_audio_tx.clone();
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
                            let _ = audio_tx.send((header, Bytes::from(body))).await;
                        }
                        UniStreamKind::FastInput => {
                            let Ok(_fast_permit) = fast_input_sem.try_acquire_owned() else {
                                uni.stop(0);
                                return;
                            };
                            let mut buf = [0u8; FastInputPacket::WIRE_LEN];
                            while uni.read_exact(&mut buf).await.is_ok() {
                                if let Ok(pkt) = FastInputPacket::decode(&buf) {
                                    match fast_input_tx.try_send(pkt) {
                                        Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
                                        Err(mpsc::error::TrySendError::Closed(_)) => {
                                            uni.stop(0);
                                            break;
                                        }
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
                                let Ok(hdr) = CursorUpdateHeader::decode_body(&hdr_buf) else {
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
                    }
                });
            }
        });

        // Concurrent QUIC unreliable datagram receive loop for 120Hz coalesced pointer/stylus
        // motion and position-only cursor updates (with sequence filtering to prevent out-of-order
        // cursor jumps).
        let dgram_conn = conn.clone();
        let dgram_handle = tokio::spawn(async move {
            let mut last_fast_seq: Option<u32> = None;
            let mut last_cursor_seq: Option<u32> = None;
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
                            let _ = fast_input_tx.try_send(dg.packet);
                        }
                    }
                    Ok(DatagramKind::CursorPosition) => {
                        if let Ok(dg) = CursorPositionDatagram::decode(&dgram)
                            && is_newer_dgram_seq(dg.seq, last_cursor_seq)
                        {
                            last_cursor_seq = Some(dg.seq);
                            let _ = cursor_tx.try_send((dg.header, Bytes::new()));
                        }
                    }
                    Err(_) => {}
                }
            }
        });

        Self {
            conn,
            peer_auth_id,
            prefetched_control: Mutex::new(prefetched_control),
            ctrl_send: Mutex::new(ctrl_send),
            ctrl_recv: Mutex::new(ControlFrameReader::new(ctrl_recv)),
            fast_input_send: Mutex::new(None),
            cursor_send: Mutex::new(None),
            fast_input_dgram_seq: AtomicU32::new(1),
            cursor_dgram_seq: AtomicU32::new(1),
            last_stylus_flags: std::sync::Mutex::new(None),
            last_gamepad_buttons: std::sync::Mutex::new([None; GAMEPAD_MAX_SLOTS as usize]),
            last_cursor_state: std::sync::Mutex::new(None),
            congestion_tracker: std::sync::Mutex::new(p2p::MonotonicCongestionAccumulator::new()),
            send_video_state: Mutex::new(SendVideoState::default()),
            recv_video_order: Mutex::new(VideoReorderBuffer::default()),
            skipped_disposable_ids: std::sync::Mutex::new(Vec::new()),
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
            fast_input_rx: Mutex::new(fast_input_rx),
            cursor_rx: Mutex::new(cursor_rx),
            asset_rx: Mutex::new(asset_rx),
            client_audio_rx: Mutex::new(client_audio_rx),
            file_authorizer: std::sync::Mutex::new(None),
            demux_task: demux_handle.abort_handle(),
            dgram_task: dgram_handle.abort_handle(),
            usb_eof_task: None,
            _usb_bridge: None,
        }
    }

    fn attach_usb_bridge(&mut self, bridge: UsbBridgeClient) {
        let conn = self.conn.clone();
        let mut eof_fut = Box::pin(bridge.eof_notify().notified_owned());
        eof_fut.as_mut().enable();
        if bridge.is_eof() {
            conn.close_with_code(0, b"usb_bridge_eof");
        } else {
            let watcher = tokio::spawn(async move {
                eof_fut.await;
                conn.close_with_code(0, b"usb_bridge_eof");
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
        let (lost, sent, path_addr, raw_congestion) = self.conn.stats_snapshot_with_path();
        let monotonic_congestion = self
            .congestion_tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .observe_path(path_addr, raw_congestion);
        (lost, sent, monotonic_congestion)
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

    /// Rebinds the underlying client UDP socket (direct QUIC) or notifies `iroh` of a network
    /// interface transition (Wi-Fi <-> 5G cellular roaming) for seamless QUIC migration.
    pub async fn rebind_network(&self) -> Result<(), TransportError> {
        self.conn.rebind_network().await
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

    /// Drains any confirmed disposable `(gop_id, frame_id)` drops observed by the stream demuxer
    /// so downstream hardware decoders (e.g. `NdkVideoDecoder`) skip them without requesting IDRs.
    pub fn take_skipped_disposable_frames(&self) -> Vec<(u32, u32)> {
        std::mem::take(
            &mut *self
                .skipped_disposable_ids
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        )
    }

    pub fn is_closed(&self) -> bool {
        self.conn.is_closed()
    }

    pub fn close(&self) {
        self.conn.close();
    }

    pub async fn send_control(&self, msg: &ControlMessage) -> Result<(), TransportError> {
        let encoded = encode_control(msg)?;
        let mut send = self.ctrl_send.lock().await;
        send.write_all(&encoded).await?;
        Ok(())
    }

    /// Receives the next Stream-0 control message.
    ///
    /// Natively cancel-safe: partial header/body bytes read from Stream 0 are preserved inside
    /// `ctrl_recv`, so dropping the returned future inside `tokio::select!` or `tokio::time::timeout`
    /// never loses bytes or corrupts Stream-0 framing.
    pub async fn recv_control(&self) -> Result<ControlMessage, TransportError> {
        if let Some(prefetched) = self.prefetched_control.lock().await.take() {
            return Ok(prefetched);
        }
        let mut recv = self.ctrl_recv.lock().await;
        match recv.read_frame().await {
            Ok(msg) => Ok(msg),
            Err(err) => {
                if let Some((code, reason)) = self.conn.application_close_detail() {
                    if code == 401 {
                        return Err(TransportError::Unauthorized(format!(
                            "host rejected connection (401: {reason})"
                        )));
                    }
                    if code != 0 {
                        return Err(TransportError::Tls(format!(
                            "peer closed connection ({code}: {reason})"
                        )));
                    }
                }
                Err(err)
            }
        }
    }

    /// Sends one encoded video frame on its own QUIC unidirectional stream with GOP-epoch fencing.
    /// Opens the QUIC uni-stream in call order before spawning the async payload write so stream IDs
    /// never invert across Tokio workers, and fires at most one stall/IDR signal per GOP so a brief
    /// Wi-Fi hiccup cannot trigger cascading bitrate crashes.
    pub async fn send_video_frame(
        &self,
        header: VideoFrameHeader,
        payload: Bytes,
    ) -> Result<bool, TransportError> {
        self.send_video_frame_inner(header, payload, None).await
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
                guard.finish();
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

    /// Sends one encoded audio packet on its own unidirectional QUIC stream (`0x03`), completely
    /// independent of video GOP fencing and control locks.
    pub async fn send_audio_frame(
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
                        return Ok::<_, std::io::Error>((f, candidate));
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
        let (mut file, temp_path) = match create_res {
            Ok(Ok(pair)) => pair,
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
                    drop(file);
                    let _ = std::fs::remove_file(&temp_path);
                    let _ = send.write_all(&[0x00]).await;
                    send.finish();
                    return Err(TransportError::FileTransfer(format!(
                        "truncated file stream: expected {} bytes, got {received}",
                        header.size_bytes
                    )));
                }
                Err(e) => {
                    drop(file);
                    let _ = std::fs::remove_file(&temp_path);
                    return Err(TransportError::FileTransfer(format!(
                        "file stream read error: {e}"
                    )));
                }
            };
            hasher.update(&buf[..n]);
            let write_res = tokio::task::spawn_blocking(move || {
                file.write_all(&buf[..n])?;
                Ok::<_, std::io::Error>((file, buf))
            })
            .await;
            match write_res {
                Ok(Ok((f, b))) => {
                    file = f;
                    buf = b;
                    received += n as u64;
                }
                Ok(Err(io_err)) => {
                    let _ = std::fs::remove_file(&temp_path);
                    let _ = send.write_all(&[0x00]).await;
                    send.finish();
                    return Err(TransportError::Io(io_err));
                }
                Err(join_err) => {
                    let _ = std::fs::remove_file(&temp_path);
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
                drop(file);
                let _ = std::fs::remove_file(&temp_path);
                let _ = send.write_all(&[0x00]).await;
                send.finish();
                return Err(TransportError::FileTransfer(
                    "file stream exceeded declared size_bytes".into(),
                ));
            }
            Err(e) => {
                drop(file);
                let _ = std::fs::remove_file(&temp_path);
                return Err(TransportError::FileTransfer(format!(
                    "file stream EOF check error: {e}"
                )));
            }
        }

        tokio::task::spawn_blocking(move || file.flush())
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
            temp_path,
            received,
            format_fingerprint_hex(&digest),
        ))
    }

    /// Sends a fixed 24-byte `FastInputPacket`:
    /// - Coalesced high-rate `PointerMove`, `PointerDelta`, steady-state `Stylus` motion, and
    ///   steady-button analog `GamepadState` motion use sequence-numbered QUIC unreliable datagrams
    ///   when supported by the peer (zero head-of-line blocking at 120Hz+), falling back gracefully
    ///   to the reliable `0x05` uni-stream.
    /// - Stylus contact/button flag transitions, `Scroll` events, and `GamepadState` button-mask
    ///   transitions or `GAMEPAD_FLAG_RELIABLE_EDGE` packets stay on the reliable `0x05` uni-stream
    ///   so button/contact/phase edges and neutral resets are never dropped.
    pub async fn send_fast_input(&self, pkt: FastInputPacket) -> Result<(), TransportError> {
        let use_datagram = match pkt.op_kind() {
            Ok(FastInputOp::PointerMove) | Ok(FastInputOp::PointerDelta) => true,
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
                let mut guard = self
                    .last_gamepad_buttons
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let steady_buttons = guard[slot] == Some(pkt.aux);
                guard[slot] = Some(pkt.aux);
                !force_reliable && steady_buttons
            }
            _ => false,
        };

        if use_datagram
            && self
                .conn
                .max_datagram_size()
                .is_some_and(|max| max >= FastInputDatagram::WIRE_LEN)
        {
            let seq = self.fast_input_dgram_seq.fetch_add(1, Ordering::Relaxed);
            let dg = FastInputDatagram { seq, packet: pkt };
            let mut wire = [0u8; FastInputDatagram::WIRE_LEN];
            dg.encode(&mut wire);
            if self
                .conn
                .send_datagram(Bytes::copy_from_slice(&wire))
                .is_ok()
            {
                return Ok(());
            }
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
        Ok(())
    }

    /// Receives the next 24-byte `FastInputPacket` from the concurrent uni-stream/datagram demuxer.
    pub async fn recv_fast_input(&self) -> Result<FastInputPacket, TransportError> {
        self.fast_input_rx
            .lock()
            .await
            .recv()
            .await
            .ok_or(TransportError::Closed)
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

        // Pure position-only motion (same visibility & shape_hash, no PNG) travels over
        // sequence-numbered QUIC datagrams for zero HOL blocking; PNG shapes and visibility/shape
        // transitions stay on the reliable `0x06` uni-stream so edges are never lost.
        let use_datagram = if png.is_empty() {
            let mut st = self
                .last_cursor_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let steady_pos = *st == Some((hdr.visible, hdr.shape_hash));
            *st = Some((hdr.visible, hdr.shape_hash));
            steady_pos
        } else {
            *self
                .last_cursor_state
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some((hdr.visible, hdr.shape_hash));
            false
        };

        if use_datagram
            && self
                .conn
                .max_datagram_size()
                .is_some_and(|max| max >= CursorPositionDatagram::WIRE_LEN)
        {
            let seq = self.cursor_dgram_seq.fetch_add(1, Ordering::Relaxed);
            let dg = CursorPositionDatagram { seq, header: hdr };
            let mut wire = [0u8; CursorPositionDatagram::WIRE_LEN];
            dg.encode(&mut wire);
            if self
                .conn
                .send_datagram(Bytes::copy_from_slice(&wire))
                .is_ok()
            {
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

    /// Receives the next valid media frame (AudioFrame with strict priority even ahead of buffered
    /// video bursts, VideoFrame through `VideoReorderBuffer` with 0ms disposable-drop skip + dynamic
    /// RTT-scaled gap timeout `[80ms, 200ms]`, or StillFrame) from the concurrent uni-stream demuxer.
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

        let reorder_timeout = compute_video_reorder_timeout(self.conn.rtt());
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
            let reorder_timeout = compute_video_reorder_timeout(self.conn.rtt());
            let gap_deadline = self
                .recv_video_order
                .lock()
                .await
                .next_gap_deadline_with(reorder_timeout);
            if !rx.audio_open && !rx.video_open && !rx.still_open {
                // Flush any remaining buffered video frame before reporting Closed.
                if let Some((header, payload)) =
                    self.recv_video_order.lock().await.pop_timed_out_with(
                        Instant::now() + VIDEO_REORDER_TIMEOUT_MAX,
                        VIDEO_REORDER_TIMEOUT_MAX,
                    )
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
                            self.skipped_disposable_ids
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push((gop_id, frame_id));
                            let mut order = self.recv_video_order.lock().await;
                            order.mark_disposable_dropped(gop_id, frame_id);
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
    async fn usb_bridge_loopback_quic_handshake_control_and_video() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let bridge_port = server
            .usb_bridge_port()
            .expect("ephemeral server must bind USB bridge");
        let fp = server.fingerprint_hex();

        let server_task = tokio::spawn(async move {
            let session = server.accept().await.expect("accept usb session");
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
            tokio::time::sleep(Duration::from_millis(80)).await;
            server.close();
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

        client.close();
        server_task.await.unwrap();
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

        let dgram_seq = || client.fast_input_dgram_seq.load(Ordering::Relaxed);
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
}
