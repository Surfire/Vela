//! QUIC Stream-per-Frame transport with:
//! - Hard 1120B UDP payload cap (safe over 5G IPv6 + FlClash TUN + Tailscale 1280B MTU)
//! - TLS 1.3 certificate SHA-256 fingerprint pinning (with TOFU first-pair support)
//! - Happy Eyeballs concurrent LAN / Tailscale / pure-Rust `iroh` P2P endpoint racing
//! - GOP-epoch fenced Stream-per-Frame video sender/receiver (zero broken reference chains)
//! - RTT-gradient adaptive bitrate controller (ABR)

pub mod abr;
pub mod p2p;
pub mod tls;
pub mod usb_bridge;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use quinn::{Endpoint, IdleTimeout, TransportConfig};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::{Mutex, Notify, mpsc};
use vela_protocol::{
    AudioFrameHeader, BIDI_STREAM_FILE_TRANSFER, ControlMessage, CursorUpdateHeader,
    FastInputPacket, FileStreamHeader, MAX_CONTROL_MSG_BYTES, SAFE_QUIC_MAX_UDP_PAYLOAD,
    StillFrameHeader, UniStreamKind, VideoFrameHeader, decode_control, encode_control,
};

pub use abr::{AbrAction, AbrController};
pub use p2p::VELA_P2P_ALPN;
pub use tls::{HostIdentity, format_fingerprint_hex, parse_fingerprint_hex, sha256_fingerprint};
pub use usb_bridge::{
    DEFAULT_USB_BRIDGE_PORT, MAX_USB_BRIDGE_PACKET_BYTES, UsbBridgeClient, UsbBridgeServer,
};

/// Max time a reference video frame stream may remain queued before triggering a new GOP IDR.
pub const REF_FRAME_STALL_MS: u64 = 200;
/// Max time a disposable non-reference video frame may remain queued before being reset.
pub const DISPOSABLE_FRAME_STALL_MS: u64 = 80;
/// Max out-of-order video frames buffered within a GOP to heal minor Wi-Fi/120fps stream
/// reordering without ever feeding out-of-order IPPP frames to the hardware decoder.
pub const MAX_VIDEO_REORDER_FRAMES: usize = 16;
/// Max bytes accepted for a single video/still stream payload (16 MiB safety bound).
pub const MAX_MEDIA_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Max bytes accepted for a single audio packet payload (64 KiB safety bound).
pub const MAX_AUDIO_FRAME_BYTES: usize = 64 * 1024;
/// Max bytes accepted for a single client-rendered cursor PNG payload (256 KiB safety bound).
pub const MAX_CURSOR_IMAGE_BYTES: usize = 256 * 1024;
/// Streaming chunk size for secondary bidi QUIC file transfers (64 KiB; never buffers whole files).
pub const FILE_STREAM_CHUNK_BYTES: usize = 64 * 1024;
/// 1-byte acknowledgment written by file receiver when stream size & write succeed.
pub const FILE_STREAM_ACK_OK: u8 = 0x01;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("TLS error: {0}")]
    Tls(String),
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

struct OwnedP2pEndpoint(iroh::Endpoint);

impl OwnedP2pEndpoint {
    fn close_async(&self) {
        if !self.0.is_closed()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let ep = self.0.clone();
            handle.spawn(async move {
                ep.close().await;
            });
        }
    }
}

impl Drop for OwnedP2pEndpoint {
    fn drop(&mut self) {
        self.close_async();
    }
}

#[derive(Clone)]
enum QuicConn {
    Direct(quinn::Connection),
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
            Self::Direct(c) => {
                let (s, r) = c.open_bi().await?;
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
            Self::Direct(c) => {
                let (s, r) = c.accept_bi().await?;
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
            Self::Direct(c) => Ok(QuicSendStream::Direct(c.open_uni().await?)),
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
            Self::Direct(c) => Ok(QuicRecvStream::Direct(c.accept_uni().await?)),
            Self::P2p { conn, .. } => {
                let r = conn
                    .accept_uni()
                    .await
                    .map_err(|e| TransportError::P2p(format!("accept_uni failed: {e}")))?;
                Ok(QuicRecvStream::P2p(r))
            }
        }
    }

    fn rtt(&self) -> Duration {
        match self {
            Self::Direct(c) => c.rtt(),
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

    fn remote_address(&self) -> SocketAddr {
        match self {
            Self::Direct(c) => c.remote_address(),
            Self::P2p { conn, .. } => {
                let paths = conn.paths();
                let chosen = paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next());
                if let Some(path) = chosen
                    && let iroh::TransportAddr::Ip(addr) = path.remote_addr()
                {
                    return *addr;
                }
                SocketAddr::from(([0, 0, 0, 0], 0))
            }
        }
    }

    fn remote_label(&self) -> String {
        match self {
            Self::Direct(c) => c.remote_address().to_string(),
            Self::P2p { conn, .. } => p2p::classify_p2p_path(conn),
        }
    }

    fn is_closed(&self) -> bool {
        match self {
            Self::Direct(c) => c.close_reason().is_some(),
            Self::P2p { conn, .. } => conn.close_reason().is_some(),
        }
    }

    fn close(&self) {
        match self {
            Self::Direct(c) => c.close(0u32.into(), b"bye"),
            Self::P2p {
                conn,
                owned_endpoint,
            } => {
                conn.close(0u32.into(), b"bye");
                if let Some(ep) = owned_endpoint {
                    ep.close_async();
                }
            }
        }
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

fn build_transport_config() -> Arc<TransportConfig> {
    let mut cfg = TransportConfig::default();
    cfg.initial_mtu(SAFE_QUIC_MAX_UDP_PAYLOAD);
    cfg.min_mtu(SAFE_QUIC_MAX_UDP_PAYLOAD);
    cfg.mtu_discovery_config(None);
    cfg.congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default()));
    cfg.initial_rtt(Duration::from_millis(15));
    cfg.keep_alive_interval(Some(Duration::from_secs(5)));
    if let Ok(timeout) = IdleTimeout::try_from(Duration::from_secs(20)) {
        cfg.max_idle_timeout(Some(timeout));
    }
    cfg.max_concurrent_uni_streams(512u32.into());
    cfg.max_concurrent_bidi_streams(16u32.into());
    Arc::new(cfg)
}

pub struct VelaServer {
    endpoint: Endpoint,
    identity: HostIdentity,
    p2p_endpoint: Option<iroh::Endpoint>,
    usb_bridge: Option<UsbBridgeServer>,
}

enum IncomingKind {
    Direct(quinn::Incoming),
    P2p(iroh::endpoint::Incoming),
}

/// Pending QUIC incoming client connection awaiting TLS + Stream-0 setup.
pub struct IncomingClient(IncomingKind);

impl IncomingClient {
    /// Completes the QUIC/TLS handshake and opens the bidirectional control stream.
    /// Bounded by a 10-second handshake timeout so stalled/aborted peers never leak tasks.
    pub async fn accept(self) -> Result<VelaSession, TransportError> {
        let conn = match self.0 {
            IncomingKind::Direct(inc) => {
                let c = tokio::time::timeout(Duration::from_secs(10), inc)
                    .await
                    .map_err(|_| {
                        TransportError::Tls("incoming QUIC handshake timed out".into())
                    })??;
                QuicConn::Direct(c)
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
            tokio::time::timeout(Duration::from_secs(10), conn.accept_bi())
                .await
                .map_err(|_| TransportError::Tls("incoming control stream timed out".into()))??;
        Ok(VelaSession::new(conn, ctrl_send, ctrl_recv))
    }
}

impl VelaServer {
    pub fn bind(bind_addr: SocketAddr, cert_dir: Option<&Path>) -> Result<Self, TransportError> {
        tls::install_crypto_provider();
        let identity = match cert_dir {
            Some(dir) => HostIdentity::load_or_generate(dir)?,
            None => HostIdentity::generate_ephemeral()?,
        };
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
            p2p_endpoint: None,
            usb_bridge,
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
                }
                Err(e) => {
                    server.close();
                    return Err(e);
                }
            }
        }
        Ok(server)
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
        if let Some(p2p_ep) = &self.p2p_endpoint {
            tokio::select! {
                direct = self.endpoint.accept() => direct.map(|inc| IncomingClient(IncomingKind::Direct(inc))),
                p2p_inc = p2p_ep.accept() => match p2p_inc {
                    Some(inc) => Some(IncomingClient(IncomingKind::P2p(inc))),
                    None => self.endpoint.accept().await.map(|inc| IncomingClient(IncomingKind::Direct(inc))),
                },
            }
        } else {
            self.endpoint
                .accept()
                .await
                .map(|inc| IncomingClient(IncomingKind::Direct(inc)))
        }
    }

    /// Accepts the next fully-established client session, skipping any failed/aborted handshakes
    /// (such as wrong TLS fingerprints or Happy Eyeballs race losers) so the accept loop never dies.
    pub async fn accept(&self) -> Option<VelaSession> {
        loop {
            let incoming = self.accept_incoming().await?;
            if let Ok(session) = incoming.accept().await {
                return Some(session);
            }
        }
    }

    pub fn close(&self) {
        if let Some(bridge) = &self.usb_bridge {
            bridge.close();
        }
        self.endpoint.close(0u32.into(), b"server shutdown");
        if let Some(p2p_ep) = &self.p2p_endpoint
            && !p2p_ep.is_closed()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let ep = p2p_ep.clone();
            handle.spawn(async move {
                ep.close().await;
            });
        }
    }
}

impl Drop for VelaServer {
    fn drop(&mut self) {
        if let Some(p2p_ep) = &self.p2p_endpoint
            && !p2p_ep.is_closed()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let ep = p2p_ep.clone();
            handle.spawn(async move {
                ep.close().await;
            });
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

/// 4-tier Happy Eyeballs concurrent QUIC race across USB-C wired bridge, LAN, Tailscale/secondary
/// IPs, and pure-Rust `iroh` P2P NAT traversal:
/// - `t = 0ms`: `127.0.0.1:47891` USB-C wired bridge (`adb reverse`); instant `ECONNREFUSED` when
///   unplugged wakes Tier 1 immediately. Returns `connected_label = "usb:wired"` when it wins.
/// - `t = +60ms` (or immediate on USB fail): `candidates[0]` (LAN mDNS)
/// - `t = +120ms`: `candidates[1..]` (Tailscale / secondary IPs)
/// - `t = +350ms`: `iroh` P2P dial (only when `p2p_enabled && p2p_endpoint_id` is non-empty;
///   wakes early when all higher-priority direct candidates fail).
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
    connect_race_with_p2p_and_usb(
        candidates,
        pinned_fp,
        p2p_endpoint_id,
        p2p_enabled,
        custom_relay_url,
        Some(DEFAULT_USB_BRIDGE_PORT),
        connect_timeout,
    )
    .await
}

/// Same as `connect_race_with_p2p`, with configurable USB-C bridge port (useful for testing).
pub async fn connect_race_with_p2p_and_usb(
    candidates: &[SocketAddr],
    pinned_fp: Option<&str>,
    p2p_endpoint_id: Option<&str>,
    p2p_enabled: bool,
    custom_relay_url: Option<&str>,
    usb_bridge_port: Option<u16>,
    connect_timeout: Duration,
) -> Result<(VelaSession, String, String), TransportError> {
    let p2p_id_owned = p2p_endpoint_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let use_p2p = p2p_enabled && p2p_id_owned.is_some();
    let use_usb = usb_bridge_port.is_some();

    if candidates.is_empty() && !use_p2p && !use_usb {
        return Err(TransportError::AllEndpointsFailed(
            "no candidate addresses or P2P endpoint ID".into(),
        ));
    }

    tls::install_crypto_provider();
    let pinned_raw = pinned_fp
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let pinned = match pinned_raw.as_deref() {
        Some(hex) => Some(
            parse_fingerprint_hex(hex)
                .map_err(|e| TransportError::Tls(format!("invalid pinned fingerprint: {e}")))?,
        ),
        None => None,
    };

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

    let usb_failed = Arc::new(Notify::new());
    let usb_done = Arc::new(AtomicBool::new(!use_usb));
    let remaining_direct = Arc::new(AtomicUsize::new(candidates.len()));
    let direct_all_failed = Arc::new(Notify::new());

    if let Some(port) = usb_bridge_port {
        let tx = tx.clone();
        let has_direct = !candidates.is_empty();
        let remaining_direct = remaining_direct.clone();
        let direct_all_failed = direct_all_failed.clone();
        let usb_failed = usb_failed.clone();
        let usb_done = usb_done.clone();
        handles.push(tokio::spawn(async move {
            // Prefer native UDP LAN / USB-NCM Ethernet at t=0ms (zero adbd TCP-over-TCP jitter;
            // verified ~100fps vs ~64fps on USB 2.0 adb reverse). Start the adb USB-C bridge after
            // +100ms (or immediately at t=0ms if no LAN candidates exist / all LAN candidates fail).
            if has_direct && remaining_direct.load(Ordering::Acquire) > 0 {
                let notified = direct_all_failed.notified();
                if remaining_direct.load(Ordering::Acquire) > 0 {
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                        _ = notified => {}
                    }
                }
            }
            let res = connect_single_usb(port, pinned, connect_timeout).await;
            match res {
                Ok(winner) => {
                    let _ = tx.send(Ok(winner)).await;
                }
                Err(e) => {
                    usb_done.store(true, Ordering::Release);
                    usb_failed.notify_waiters();
                    let _ = tx.send(Err(format!("usb:{port}: {e}"))).await;
                }
            }
        }));
    }

    for (idx, &addr) in candidates.iter().enumerate() {
        let tx = tx.clone();
        let remaining_direct = remaining_direct.clone();
        let direct_all_failed = direct_all_failed.clone();
        handles.push(tokio::spawn(async move {
            if idx > 0 {
                // Tier 2: Tailscale / secondary IPs start at +140ms.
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
                        direct_all_failed.notify_waiters();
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
        let usb_failed = usb_failed.clone();
        let usb_done = usb_done.clone();
        let direct_all_failed = direct_all_failed.clone();
        let remaining_direct = remaining_direct.clone();
        let pinned_passthrough = pinned_raw.unwrap_or_default();
        handles.push(tokio::spawn(async move {
            if has_direct && remaining_direct.load(Ordering::Acquire) > 0 {
                // Tier 3: P2P starts at +350ms, or immediately if all direct candidates already failed.
                let notified = direct_all_failed.notified();
                if remaining_direct.load(Ordering::Acquire) > 0 {
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(350)) => {}
                        _ = notified => {}
                    }
                }
            } else if use_usb {
                // Empty LAN candidates: give USB-C wired bridge at most 60ms (wakes <1ms on ECONNREFUSED).
                let notified = usb_failed.notified();
                if !usb_done.load(Ordering::Acquire) {
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(60)) => {}
                        _ = notified => {}
                    }
                }
            }
            let res = connect_single_p2p(
                &p2p_id,
                relay_owned.as_deref(),
                connect_timeout,
                pinned_passthrough,
            )
            .await;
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
    Err(TransportError::AllEndpointsFailed(errors.join("; ")))
}

async fn connect_single_usb(
    bridge_port: u16,
    pinned: Option<[u8; 32]>,
    timeout: Duration,
) -> Result<(VelaSession, String, String), TransportError> {
    let (local_udp_addr, guard) = UsbBridgeClient::connect(bridge_port).await?;
    let (mut session, _addr, fp_hex) = connect_single(local_udp_addr, pinned, timeout).await?;
    session.attach_usb_bridge(guard);
    Ok((session, "usb:wired".to_string(), fp_hex))
}

async fn connect_single(
    addr: SocketAddr,
    pinned: Option<[u8; 32]>,
    timeout: Duration,
) -> Result<(VelaSession, SocketAddr, String), TransportError> {
    let bind_addr: SocketAddr = if addr.is_ipv6() {
        "[::]:0".parse().unwrap()
    } else {
        "0.0.0.0:0".parse().unwrap()
    };
    let mut endpoint = Endpoint::client(bind_addr)?;
    let (mut client_config, observed_fp) = tls::build_client_config(pinned)?;
    client_config.transport_config(build_transport_config());
    endpoint.set_default_client_config(client_config);

    let connecting = endpoint.connect(addr, "vela.local")?;
    let conn = tokio::time::timeout(timeout, connecting)
        .await
        .map_err(|_| TransportError::Tls("QUIC handshake timed out".into()))??;

    let qconn = QuicConn::Direct(conn);
    let (ctrl_send, ctrl_recv) = qconn.open_bi().await?;
    let fp_hex = observed_fp
        .lock()
        .unwrap()
        .map(|b| format_fingerprint_hex(&b))
        .unwrap_or_default();

    Ok((VelaSession::new(qconn, ctrl_send, ctrl_recv), addr, fp_hex))
}

async fn connect_single_p2p(
    endpoint_id_str: &str,
    custom_relay_url: Option<&str>,
    timeout: Duration,
    pinned_passthrough: String,
) -> Result<(VelaSession, String, String), TransportError> {
    let (ep, conn, path_label) = p2p::dial_p2p(endpoint_id_str, custom_relay_url, timeout).await?;
    let qconn = QuicConn::P2p {
        conn,
        owned_endpoint: Some(Arc::new(OwnedP2pEndpoint(ep))),
    };
    let (ctrl_send, ctrl_recv) = qconn.open_bi().await?;
    Ok((
        VelaSession::new(qconn, ctrl_send, ctrl_recv),
        path_label,
        pinned_passthrough,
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
    is_disposable: bool,
    started_at: Instant,
    abort_handle: tokio::task::AbortHandle,
}

#[derive(Default)]
struct SendVideoState {
    active_gop: u32,
    stall_notified_gop: u32,
    in_flight: Vec<InFlightStream>,
}

/// Small bounded GOP-aware reorder buffer that heals minor Wi-Fi/QUIC uni-stream reordering
/// (e.g. a small P-frame arriving 0.5ms ahead of a larger preceding frame) so IPPP decoders
/// always receive frames in strict monotonic `(gop_id, frame_id)` order.
#[derive(Default)]
struct VideoReorderBuffer {
    latest_gop: u32,
    next_expected_frame: Option<u32>,
    buffered: BTreeMap<(u32, u32), (VideoFrameHeader, Bytes)>,
}

impl VideoReorderBuffer {
    fn pop_ready(&mut self) -> Option<(VideoFrameHeader, Bytes)> {
        let expected = self.next_expected_frame?;
        let ready = self.buffered.remove(&(self.latest_gop, expected))?;
        self.next_expected_frame = Some(expected.wrapping_add(1));
        Some(ready)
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

    fn push(
        &mut self,
        header: VideoFrameHeader,
        payload: Bytes,
    ) -> Option<(VideoFrameHeader, Bytes)> {
        if header.is_keyframe() && header.gop_id >= self.latest_gop {
            // Keep any delta frames from this exact new GOP that arrived slightly ahead of the IDR,
            // and drop everything from obsolete older GOPs.
            let new_gop = header.gop_id;
            let key_fid = header.frame_id;
            self.buffered
                .retain(|&(g, f), _| g == new_gop && f > key_fid);
            self.latest_gop = new_gop;
            self.next_expected_frame = Some(key_fid.wrapping_add(1));
            return Some((header, payload));
        }

        if header.gop_id < self.latest_gop {
            return None;
        }

        if header.gop_id == self.latest_gop {
            match self.next_expected_frame {
                None => {
                    self.next_expected_frame = Some(header.frame_id.wrapping_add(1));
                    return Some((header, payload));
                }
                Some(expected) if header.frame_id == expected => {
                    self.next_expected_frame = Some(expected.wrapping_add(1));
                    return Some((header, payload));
                }
                Some(expected) if header.frame_id < expected => {
                    return None;
                }
                Some(_) => {}
            }
        }

        // Either an out-of-order P-frame in the current GOP or a delta from a newer GOP that beat
        // its IDR by a fraction of a millisecond. Buffer briefly up to MAX_VIDEO_REORDER_FRAMES.
        self.buffered
            .insert((header.gop_id, header.frame_id), (header, payload));
        if self.buffered.len() > MAX_VIDEO_REORDER_FRAMES
            && let Some(((gop, fid), item)) = self.buffered.pop_first()
        {
            self.latest_gop = gop;
            self.next_expected_frame = Some(fid.wrapping_add(1));
            return Some(item);
        }
        None
    }
}

struct MediaReceivers {
    audio_rx: mpsc::Receiver<(AudioFrameHeader, Bytes)>,
    video_rx: mpsc::Receiver<(VideoFrameHeader, Bytes)>,
    still_rx: mpsc::Receiver<(StillFrameHeader, Bytes)>,
    audio_open: bool,
    video_open: bool,
    still_open: bool,
}

/// Active bidirectional QUIC session (shared symmetric API for Mac Host and Android Client,
/// unified transparently across USB-C wired bridge, direct `quinn` QUIC, and `iroh` P2P).
pub struct VelaSession {
    conn: QuicConn,
    ctrl_send: Mutex<QuicSendStream>,
    ctrl_recv: Mutex<QuicRecvStream>,
    fast_input_send: Mutex<Option<QuicSendStream>>,
    cursor_send: Mutex<Option<QuicSendStream>>,
    send_video_state: Mutex<SendVideoState>,
    recv_video_order: Mutex<VideoReorderBuffer>,
    latest_video_gop: Arc<AtomicU32>,
    media_rx: Mutex<MediaReceivers>,
    fast_input_rx: Mutex<mpsc::Receiver<FastInputPacket>>,
    cursor_rx: Mutex<mpsc::Receiver<(CursorUpdateHeader, Bytes)>>,
    demux_task: tokio::task::AbortHandle,
    _usb_bridge: Option<UsbBridgeClient>,
}

impl Drop for VelaSession {
    fn drop(&mut self) {
        self.demux_task.abort();
    }
}

impl VelaSession {
    fn new(conn: QuicConn, ctrl_send: QuicSendStream, ctrl_recv: QuicRecvStream) -> Self {
        let (audio_tx, audio_rx) = mpsc::channel(64);
        let (video_tx, video_rx) = mpsc::channel(32);
        let (still_tx, still_rx) = mpsc::channel(8);
        let (fast_input_tx, fast_input_rx) = mpsc::channel(256);
        let (cursor_tx, cursor_rx) = mpsc::channel(32);
        let latest_video_gop = Arc::new(AtomicU32::new(0));

        // Single concurrent uni-stream accept/demux loop: immediately spawns lightweight readers
        // per incoming uni-stream so a 200KB video IDR NEVER delays 20ms Opus audio (0x03),
        // CursorUpdate (0x06), or FastInput (0x05).
        let demux_conn = conn.clone();
        let demux_latest_gop = latest_video_gop.clone();
        let demux_handle = tokio::spawn(async move {
            loop {
                let mut uni = match demux_conn.accept_uni().await {
                    Ok(u) => u,
                    Err(_) => break,
                };
                let audio_tx = audio_tx.clone();
                let video_tx = video_tx.clone();
                let still_tx = still_tx.clone();
                let fast_input_tx = fast_input_tx.clone();
                let cursor_tx = cursor_tx.clone();
                let latest_gop = demux_latest_gop.clone();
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
                            let Ok(body) = uni.read_to_end(MAX_MEDIA_FRAME_BYTES).await else {
                                return;
                            };
                            let _ = video_tx.send((header, Bytes::from(body))).await;
                        }
                        UniStreamKind::StillFrame => {
                            let mut hdr_buf = [0u8; StillFrameHeader::WIRE_LEN];
                            if uni.read_exact(&mut hdr_buf).await.is_err() {
                                return;
                            }
                            let Ok(header) = StillFrameHeader::decode_body(&hdr_buf) else {
                                return;
                            };
                            let Ok(body) = uni.read_to_end(MAX_MEDIA_FRAME_BYTES).await else {
                                return;
                            };
                            let _ = still_tx.send((header, Bytes::from(body))).await;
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
                            let mut buf = [0u8; FastInputPacket::WIRE_LEN];
                            while uni.read_exact(&mut buf).await.is_ok() {
                                if let Ok(pkt) = FastInputPacket::decode(&buf)
                                    && fast_input_tx.send(pkt).await.is_err()
                                {
                                    break;
                                }
                            }
                        }
                        UniStreamKind::CursorUpdate => {
                            let mut hdr_buf = [0u8; CursorUpdateHeader::WIRE_LEN];
                            while uni.read_exact(&mut hdr_buf).await.is_ok() {
                                let Ok(hdr) = CursorUpdateHeader::decode_body(&hdr_buf) else {
                                    break;
                                };
                                let img_len = hdr.img_len as usize;
                                if img_len > MAX_CURSOR_IMAGE_BYTES {
                                    uni.stop(0);
                                    break;
                                }
                                let png = if img_len > 0 {
                                    let mut img = vec![0u8; img_len];
                                    if uni.read_exact(&mut img).await.is_err() {
                                        break;
                                    }
                                    Bytes::from(img)
                                } else {
                                    Bytes::new()
                                };
                                if cursor_tx.send((hdr, png)).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
            }
        });

        Self {
            conn,
            ctrl_send: Mutex::new(ctrl_send),
            ctrl_recv: Mutex::new(ctrl_recv),
            fast_input_send: Mutex::new(None),
            cursor_send: Mutex::new(None),
            send_video_state: Mutex::new(SendVideoState::default()),
            recv_video_order: Mutex::new(VideoReorderBuffer::default()),
            latest_video_gop,
            media_rx: Mutex::new(MediaReceivers {
                audio_rx,
                video_rx,
                still_rx,
                audio_open: true,
                video_open: true,
                still_open: true,
            }),
            fast_input_rx: Mutex::new(fast_input_rx),
            cursor_rx: Mutex::new(cursor_rx),
            demux_task: demux_handle.abort_handle(),
            _usb_bridge: None,
        }
    }

    fn attach_usb_bridge(&mut self, bridge: UsbBridgeClient) {
        self._usb_bridge = Some(bridge);
    }

    pub fn rtt(&self) -> Duration {
        self.conn.rtt()
    }

    pub fn remote_address(&self) -> SocketAddr {
        self.conn.remote_address()
    }

    /// Human-readable peer endpoint label: `"ip:port"` for direct QUIC, or
    /// `"p2p:direct:<short_id>"` / `"p2p:relay:<short_id>"` for `iroh` P2P.
    pub fn remote_label(&self) -> String {
        self.conn.remote_label()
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

    pub async fn recv_control(&self) -> Result<ControlMessage, TransportError> {
        let mut recv = self.ctrl_recv.lock().await;
        let mut len_buf = [0u8; 4];
        recv.read_exact(&mut len_buf).await?;
        let len = u32::from_be_bytes(len_buf) as usize;
        if len > MAX_CONTROL_MSG_BYTES {
            return Err(TransportError::Protocol(
                vela_protocol::ProtocolError::MessageTooLarge(len),
            ));
        }
        let mut body = vec![0u8; len];
        recv.read_exact(&mut body).await?;
        Ok(decode_control(&body)?)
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
        let mut needs_idr = false;
        let now = Instant::now();
        {
            let mut state = self.send_video_state.lock().await;
            if header.is_keyframe() && header.gop_id > state.active_gop {
                state.active_gop = header.gop_id;
                // Abort any obsolete streams from older GOPs so they never block bandwidth.
                for item in &state.in_flight {
                    if item.gop_id < header.gop_id {
                        item.abort_handle.abort();
                    }
                }
                state.in_flight.retain(|item| item.gop_id >= header.gop_id);
            } else {
                // Prune finished or stalled streams with strict GOP reference discipline:
                // disposable frames are cancelled after 80ms; stalled reference frames (>200ms)
                // request at most ONE new IDR per GOP instead of cascading bitrate drops.
                let mut saw_ref_stall = false;
                state.in_flight.retain(|item| {
                    if item.abort_handle.is_finished() {
                        return false;
                    }
                    let age_ms = now.duration_since(item.started_at).as_millis() as u64;
                    if item.is_disposable && age_ms > DISPOSABLE_FRAME_STALL_MS {
                        item.abort_handle.abort();
                        return false;
                    }
                    if !item.is_disposable && age_ms > REF_FRAME_STALL_MS {
                        saw_ref_stall = true;
                    }
                    true
                });
                if saw_ref_stall && state.stall_notified_gop < state.active_gop {
                    state.stall_notified_gop = state.active_gop;
                    needs_idr = true;
                }
            }
        }

        let mut head = BytesMut::with_capacity(1 + VideoFrameHeader::WIRE_LEN);
        header.encode(&mut head);
        let head = head.freeze();

        // Open the QUIC unidirectional stream sequentially and assign strictly decreasing
        // priority per frame_id so QUIC always finishes transmitting frame N before frame N+1
        // instead of round-robinning small P-frames ahead of a larger IDR/P-frame at 120fps.
        let mut uni = self.conn.open_uni().await?;
        let video_priority = -(header.frame_id.min(i32::MAX as u32) as i32);
        uni.set_priority(video_priority);
        let handle = tokio::spawn(async move {
            if uni.write_all(&head).await.is_ok() && uni.write_all(&payload).await.is_ok() {
                uni.finish();
            } else {
                uni.reset(1);
            }
        });

        let mut state = self.send_video_state.lock().await;
        state.in_flight.push(InFlightStream {
            gop_id: header.gop_id,
            is_disposable: header.is_disposable(),
            started_at: now,
            abort_handle: handle.abort_handle(),
        });
        Ok(needs_idr)
    }

    /// Sends a lossless/high-quality 4:4:4 still overlay image (Hybrid Still-Sharpness).
    pub async fn send_still_frame(
        &self,
        header: StillFrameHeader,
        payload: Bytes,
    ) -> Result<(), TransportError> {
        let mut head = BytesMut::with_capacity(1 + StillFrameHeader::WIRE_LEN);
        header.encode(&mut head);
        let mut uni = self.conn.open_uni().await?;
        uni.write_all(&head).await?;
        uni.write_all(&payload).await?;
        uni.finish();
        Ok(())
    }

    /// Sends one encoded audio packet on its own unidirectional QUIC stream, completely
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

    /// Streams a local file to the peer over a secondary bidirectional QUIC stream prefixed with
    /// `BIDI_STREAM_FILE_TRANSFER (0x04)`. Streams in 64 KiB chunks, computes SHA-256 on the fly
    /// without buffering the file in RAM, and waits for a 1-byte `0x01` acknowledgment.
    pub async fn send_file_stream(
        &self,
        transfer_id: u64,
        path: &Path,
    ) -> Result<(u64, String), TransportError> {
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
        send.write_all(&head).await?;

        let mut hasher = Sha256::new();
        let mut remaining = size_bytes;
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

        let dest_owned = dest_dir.to_path_buf();
        let transfer_id = header.transfer_id;
        let (mut file, temp_path) = tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&dest_owned)?;
            let pid = std::process::id();
            for _ in 0..64 {
                let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
                let candidate =
                    dest_owned.join(format!("vela_xfer_{transfer_id}_{pid}_{seq}.part"));
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&candidate)
                {
                    Ok(f) => return Ok::<_, std::io::Error>((f, candidate)),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                }
            }
            Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "could not allocate unique temp file",
            ))
        })
        .await
        .map_err(|e| {
            TransportError::FileTransfer(format!("temp file create task failed: {e}"))
        })??;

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

    /// Sends a fixed 24-byte `FastInputPacket` over the persistent `0x05` uni-stream (zero JSON).
    pub async fn send_fast_input(&self, pkt: FastInputPacket) -> Result<(), TransportError> {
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

    /// Receives the next 24-byte `FastInputPacket` from the concurrent uni-stream demuxer.
    pub async fn recv_fast_input(&self) -> Result<FastInputPacket, TransportError> {
        self.fast_input_rx
            .lock()
            .await
            .recv()
            .await
            .ok_or(TransportError::Closed)
    }

    /// Sends a `CursorUpdateHeader` + optional PNG bitmap over the persistent `0x06` uni-stream.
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

    /// Receives the next valid media frame (AudioFrame with strict priority, VideoFrame through
    /// `VideoReorderBuffer`, or StillFrame) from the concurrent uni-stream demuxer.
    pub async fn recv_media(&self) -> Result<ReceivedMedia, TransportError> {
        // Fast path: drain any already-buffered consecutive video frame immediately.
        if let Some((header, payload)) = self.recv_video_order.lock().await.pop_ready() {
            return Ok(ReceivedMedia::Video { header, payload });
        }

        let mut rx_guard = self.media_rx.lock().await;
        let rx = &mut *rx_guard;
        loop {
            if !rx.audio_open && !rx.video_open && !rx.still_open {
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
                res = rx.video_rx.recv(), if rx.video_open => {
                    match res {
                        Some((header, payload)) => {
                            let mut order = self.recv_video_order.lock().await;
                            if !order.should_accept_header(&header) {
                                continue;
                            }
                            let ready = order.push(header, payload);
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

        let (c1, png1) = client.recv_cursor_update().await.expect("cursor 1");
        assert!(c1.visible);
        assert_eq!(c1.shape_hash, 0x1122_3344_5566_7788);
        assert_eq!(&png1[..], b"\x89PNGDATA");

        let (c2, png2) = client.recv_cursor_update().await.expect("cursor 2");
        assert!(c2.visible);
        assert_eq!(c2.img_len, 0);
        assert!(png2.is_empty());
        assert!((c2.x_norm - 0.45).abs() < 1e-6);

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
}
