//! QUIC Stream-per-Frame transport with:
//! - Hard 1120B UDP payload cap (safe over 5G IPv6 + FlClash TUN + Tailscale 1280B MTU)
//! - TLS 1.3 certificate SHA-256 fingerprint pinning (with TOFU first-pair support)
//! - Happy Eyeballs concurrent LAN / Tailscale endpoint racing
//! - GOP-epoch fenced Stream-per-Frame video sender/receiver (zero broken reference chains)
//! - RTT-gradient adaptive bitrate controller (ABR)

pub mod abr;
pub mod tls;

use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use quinn::{Connection, Endpoint, IdleTimeout, RecvStream, SendStream, TransportConfig};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::Mutex;
use vela_protocol::{
    AudioFrameHeader, BIDI_STREAM_FILE_TRANSFER, ControlMessage, FileStreamHeader,
    MAX_CONTROL_MSG_BYTES, SAFE_QUIC_MAX_UDP_PAYLOAD, StillFrameHeader, UniStreamKind,
    VideoFrameHeader, decode_control, encode_control,
};

pub use abr::{AbrAction, AbrController};
pub use tls::{HostIdentity, format_fingerprint_hex, parse_fingerprint_hex, sha256_fingerprint};

/// Max time a reference video frame stream may remain queued before triggering a new GOP IDR.
pub const REF_FRAME_STALL_MS: u64 = 120;
/// Max time a disposable non-reference video frame may remain queued before being reset.
pub const DISPOSABLE_FRAME_STALL_MS: u64 = 80;
/// Max bytes accepted for a single video/still stream payload (16 MiB safety bound).
pub const MAX_MEDIA_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Max bytes accepted for a single audio packet payload (64 KiB safety bound).
pub const MAX_AUDIO_FRAME_BYTES: usize = 64 * 1024;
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
    #[error("all candidate endpoints failed: {0}")]
    AllEndpointsFailed(String),
    #[error("connection closed")]
    Closed,
}

fn build_transport_config() -> Arc<TransportConfig> {
    let mut cfg = TransportConfig::default();
    cfg.initial_mtu(SAFE_QUIC_MAX_UDP_PAYLOAD);
    cfg.min_mtu(SAFE_QUIC_MAX_UDP_PAYLOAD);
    cfg.mtu_discovery_config(None);
    cfg.keep_alive_interval(Some(Duration::from_secs(5)));
    if let Ok(timeout) = IdleTimeout::try_from(Duration::from_secs(20)) {
        cfg.max_idle_timeout(Some(timeout));
    }
    cfg.max_concurrent_uni_streams(256u32.into());
    cfg.max_concurrent_bidi_streams(16u32.into());
    Arc::new(cfg)
}

pub struct VelaServer {
    endpoint: Endpoint,
    identity: HostIdentity,
}

/// Pending QUIC incoming client connection awaiting TLS + Stream-0 setup.
pub struct IncomingClient(quinn::Incoming);

impl IncomingClient {
    /// Completes the QUIC/TLS handshake and opens the bidirectional control stream.
    /// Bounded by a 10-second handshake timeout so stalled/aborted peers never leak tasks.
    pub async fn accept(self) -> Result<VelaSession, TransportError> {
        let conn = tokio::time::timeout(Duration::from_secs(10), self.0)
            .await
            .map_err(|_| TransportError::Tls("incoming QUIC handshake timed out".into()))??;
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
        Ok(Self { endpoint, identity })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, TransportError> {
        Ok(self.endpoint.local_addr()?)
    }

    pub fn fingerprint_hex(&self) -> String {
        format_fingerprint_hex(&self.identity.fingerprint)
    }

    /// Returns the next raw incoming QUIC connection immediately without blocking on handshake.
    /// Returns `None` only when the server endpoint itself has been closed.
    pub async fn accept_incoming(&self) -> Option<IncomingClient> {
        self.endpoint.accept().await.map(IncomingClient)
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
        self.endpoint.close(0u32.into(), b"server shutdown");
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

    let (ctrl_send, ctrl_recv) = conn.open_bi().await?;
    let fp_hex = observed_fp
        .lock()
        .unwrap()
        .map(|b| format_fingerprint_hex(&b))
        .unwrap_or_default();

    Ok((VelaSession::new(conn, ctrl_send, ctrl_recv), addr, fp_hex))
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

/// Active bidirectional QUIC session (shared symmetric API for Mac Host and Android Client).
pub struct VelaSession {
    conn: Connection,
    ctrl_send: Mutex<SendStream>,
    ctrl_recv: Mutex<RecvStream>,
    in_flight_video: Mutex<Vec<InFlightStream>>,
    active_send_gop: Mutex<u32>,
    latest_recv_gop: Mutex<u32>,
}

impl VelaSession {
    fn new(conn: Connection, ctrl_send: SendStream, ctrl_recv: RecvStream) -> Self {
        Self {
            conn,
            ctrl_send: Mutex::new(ctrl_send),
            ctrl_recv: Mutex::new(ctrl_recv),
            in_flight_video: Mutex::new(Vec::new()),
            active_send_gop: Mutex::new(0),
            latest_recv_gop: Mutex::new(0),
        }
    }

    pub fn rtt(&self) -> Duration {
        self.conn.rtt()
    }

    pub fn remote_address(&self) -> SocketAddr {
        self.conn.remote_address()
    }

    pub fn close(&self) {
        self.conn.close(0u32.into(), b"bye");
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
    /// Returns `true` if a reference frame was detected as stalled (>120ms) and the caller
    /// should trigger a fresh IDR keyframe on the encoder.
    pub async fn send_video_frame(
        &self,
        header: VideoFrameHeader,
        payload: Bytes,
    ) -> Result<bool, TransportError> {
        let mut needs_idr = false;
        {
            let mut active_gop = self.active_send_gop.lock().await;
            let mut in_flight = self.in_flight_video.lock().await;
            let now = Instant::now();

            if header.is_keyframe() && header.gop_id > *active_gop {
                *active_gop = header.gop_id;
                // Abort any obsolete streams from older GOPs so they never block bandwidth.
                for item in in_flight.iter() {
                    if item.gop_id < header.gop_id {
                        item.abort_handle.abort();
                    }
                }
                in_flight.retain(|item| item.gop_id >= header.gop_id);
            } else {
                // Prune finished or stalled streams with strict GOP reference discipline:
                // disposable frames are cancelled after 80ms; stalled reference frames (>120ms)
                // request a new IDR instead of breaking the IPPP chain mid-GOP.
                in_flight.retain(|item| {
                    if item.abort_handle.is_finished() {
                        return false;
                    }
                    let age_ms = now.duration_since(item.started_at).as_millis() as u64;
                    if item.is_disposable && age_ms > DISPOSABLE_FRAME_STALL_MS {
                        item.abort_handle.abort();
                        return false;
                    }
                    if !item.is_disposable && age_ms > REF_FRAME_STALL_MS {
                        needs_idr = true;
                    }
                    true
                });
            }
        }

        let mut head = BytesMut::with_capacity(1 + VideoFrameHeader::WIRE_LEN);
        header.encode(&mut head);
        let head = head.freeze();

        let conn = self.conn.clone();
        let handle = tokio::spawn(async move {
            if let Ok(mut uni) = conn.open_uni().await {
                if uni.write_all(&head).await.is_ok() && uni.write_all(&payload).await.is_ok() {
                    let _ = uni.finish();
                } else {
                    let _ = uni.reset(1u32.into());
                }
            }
        });

        let mut in_flight = self.in_flight_video.lock().await;
        in_flight.push(InFlightStream {
            gop_id: header.gop_id,
            is_disposable: header.is_disposable(),
            started_at: Instant::now(),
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
        let _ = uni.finish();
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
        uni.write_all(&head).await?;
        uni.write_all(&payload).await?;
        let _ = uni.finish();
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
                let _ = send.reset(1u32.into());
                return Err(TransportError::FileTransfer(format!(
                    "unexpected EOF while streaming file ({remaining} bytes remaining)"
                )));
            }
            hasher.update(&buf[..n]);
            send.write_all(&buf[..n]).await?;
            remaining -= n as u64;
        }
        let _ = send.finish();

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
            let _ = send.finish();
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
                    let _ = send.finish();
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
                    let _ = send.finish();
                    return Err(TransportError::Io(io_err));
                }
                Err(join_err) => {
                    let _ = std::fs::remove_file(&temp_path);
                    let _ = send.write_all(&[0x00]).await;
                    let _ = send.finish();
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
                let _ = send.finish();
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
        let _ = send.finish();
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

    /// Receives the next valid media frame (VideoFrame, StillFrame, or AudioFrame), silently
    /// dropping obsolete video frames from superseded GOPs.
    pub async fn recv_media(&self) -> Result<ReceivedMedia, TransportError> {
        loop {
            let mut uni = self.conn.accept_uni().await?;
            let mut kind_byte = [0u8; 1];
            if uni.read_exact(&mut kind_byte).await.is_err() {
                continue;
            }
            let Ok(kind) = UniStreamKind::try_from(kind_byte[0]) else {
                continue;
            };
            match kind {
                UniStreamKind::VideoFrame => {
                    let mut hdr_buf = [0u8; VideoFrameHeader::WIRE_LEN];
                    if uni.read_exact(&mut hdr_buf).await.is_err() {
                        continue;
                    }
                    let Ok(header) = VideoFrameHeader::decode_body(&hdr_buf) else {
                        continue;
                    };

                    // GOP epoch fence: drop frames belonging to an already-superseded GOP.
                    {
                        let mut latest = self.latest_recv_gop.lock().await;
                        if header.is_keyframe() && header.gop_id >= *latest {
                            *latest = header.gop_id;
                        } else if header.gop_id < *latest {
                            let _ = uni.stop(0u32.into());
                            continue;
                        }
                    }

                    let Ok(body) = uni.read_to_end(MAX_MEDIA_FRAME_BYTES).await else {
                        continue;
                    };
                    return Ok(ReceivedMedia::Video {
                        header,
                        payload: Bytes::from(body),
                    });
                }
                UniStreamKind::StillFrame => {
                    let mut hdr_buf = [0u8; StillFrameHeader::WIRE_LEN];
                    if uni.read_exact(&mut hdr_buf).await.is_err() {
                        continue;
                    }
                    let Ok(header) = StillFrameHeader::decode_body(&hdr_buf) else {
                        continue;
                    };
                    let Ok(body) = uni.read_to_end(MAX_MEDIA_FRAME_BYTES).await else {
                        continue;
                    };
                    return Ok(ReceivedMedia::Still {
                        header,
                        payload: Bytes::from(body),
                    });
                }
                UniStreamKind::AudioFrame => {
                    let mut hdr_buf = [0u8; AudioFrameHeader::WIRE_LEN];
                    if uni.read_exact(&mut hdr_buf).await.is_err() {
                        continue;
                    }
                    let Ok(header) = AudioFrameHeader::decode_body(&hdr_buf) else {
                        continue;
                    };
                    let Ok(body) = uni.read_to_end(MAX_AUDIO_FRAME_BYTES).await else {
                        let _ = uni.stop(0u32.into());
                        continue;
                    };
                    return Ok(ReceivedMedia::Audio {
                        header,
                        payload: Bytes::from(body),
                    });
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
}
