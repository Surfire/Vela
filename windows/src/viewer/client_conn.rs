//! Direct Rust `vela-transport` client connection runner for Windows Desktop Viewer.
//!
//! Zero FFI, zero polling: binds a persistent Ed25519 client identity in
//! `%LOCALAPPDATA%\Vela\client-identity\`, races LAN/Tailscale/P2P connections via
//! `connect_race_with_p2p`, runs concurrent control/video/still/audio/cursor receive tasks,
//! and dispatches outbound control + 120Hz `FastInputPacket` (QUIC datagram-first).

use crate::session::file_transfer::{
    MAX_INCOMING_FILE_BYTES, PendingFileOffer, PendingFileOfferRegistry,
    finalize_received_file_with_path,
};
use crate::viewer::display_planner::ViewerDisplayTarget;
use crate::viewer::saved_hosts::SavedHost;
use crate::viewer::video_decoder::preferred_client_video_codec;
use bytes::Bytes;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{Notify, mpsc};
use vela_protocol::{
    AudioFrameHeader, ControlMessage, CursorUpdateHeader, FastInputPacket,
    PROTOCOL_EXTENSION_VERSION_V5, PROTOCOL_VERSION, StillFrameHeader, VideoFrameHeader,
};
use vela_transport::{ReceivedMedia, TransportError, VelaSession};

/// Semantic category for a Viewer client slot disconnect / handshake failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisconnectKind {
    /// Local user explicitly closed or disconnected the slot.
    UserRequested,
    /// Host rejected the pairing token or mTLS client certificate (`401: unauthorized`).
    PairingRejected,
    /// Transient network drop, dial error, or handshake timeout — user can retry immediately.
    NetworkLost,
    /// Remote host explicitly sent `ControlMessage::Disconnect`.
    RemoteClosed,
}

impl DisconnectKind {
    pub fn as_wire_str(self) -> &'static str {
        match self {
            Self::UserRequested => "user_requested",
            Self::PairingRejected => "pairing_rejected",
            Self::NetworkLost => "network_lost",
            Self::RemoteClosed => "remote_closed",
        }
    }
}

/// Fast auto-reconnect retry schedule (`[200, 450, 900, 1800, 3500, 6000]` ms) when a remote
/// host closes QUIC for a session switch (`"session handoff"` / `"server shutdown (code 0)"`).
pub const SESSION_HANDOFF_RETRY_DELAYS_MS: [u64; 6] = [200, 450, 900, 1_800, 3_500, 6_000];

/// Returns `true` when a transport disconnect reason indicates a remote session switch or
/// graceful daemon handoff (`"session handoff"` or `"server shutdown (code 0)"`).
pub fn is_session_handoff_disconnect(reason: &str) -> bool {
    let lower = reason.trim().to_ascii_lowercase();
    // Match the complete peer reason, including when wrapped in a QUIC read error.
    let detail = lower.strip_prefix("control closed: ").unwrap_or(&lower);
    let detail = detail
        .strip_prefix("quic read error: connection lost (")
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(detail);
    let detail = detail.strip_prefix("closed by peer: ").unwrap_or(detail);
    let message = detail.strip_suffix(" (code 0)").unwrap_or(detail);
    matches!(
        message,
        "session handoff" | "session_handoff" | "server shutdown"
    )
}

/// Classifies a transport / handshake error string into a typed [`DisconnectKind`].
pub fn classify_disconnect_reason(reason: &str, user_closed: bool) -> DisconnectKind {
    if user_closed {
        return DisconnectKind::UserRequested;
    }
    let lower = reason.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return DisconnectKind::UserRequested;
    }
    if vela_transport::is_auth_rejection(reason)
        || reason.contains("配对码")
        || reason.contains("未授权")
    {
        return DisconnectKind::PairingRejected;
    }
    if lower.contains("cancel")
        || lower.contains("closed locally")
        || lower.contains("locally closed")
    {
        return DisconnectKind::UserRequested;
    }
    // A failed or rejected switch is an explicit close, even during the unlock grace period.
    if reason.contains("远程主机主动断开")
        || lower.contains("remote host disconnected")
        || lower.contains("peer closed connection (")
        || (lower.contains("(code ") && !lower.contains("(code 0)"))
        || (["session handoff", "session_handoff", "server shutdown"]
            .iter()
            .any(|signal| lower.contains(signal))
            && !is_session_handoff_disconnect(reason))
    {
        return DisconnectKind::RemoteClosed;
    }
    DisconnectKind::NetworkLost
}

/// Media or control event emitted by a live [`ViewerClientSlot`].
#[derive(Debug)]
pub enum ClientSlotEvent {
    /// Emitted ONLY after the remote host confirms application-layer authentication via `HelloAck`.
    Connected {
        slot_id: String,
        remote_label: String,
        fingerprint: String,
    },
    Disconnected {
        slot_id: String,
        kind: DisconnectKind,
        reason: String,
    },
    Control {
        slot_id: String,
        msg: ControlMessage,
    },
    VideoFrame {
        slot_id: String,
        header: VideoFrameHeader,
        payload: Bytes,
    },
    StillFrame {
        slot_id: String,
        header: StillFrameHeader,
        payload: Bytes,
    },
    AudioFrame {
        slot_id: String,
        header: AudioFrameHeader,
        payload: Bytes,
    },
    CursorUpdate {
        slot_id: String,
        header: CursorUpdateHeader,
        png: Bytes,
    },
    FileReceived {
        slot_id: String,
        transfer_id: u64,
        filename: String,
        saved_path: Option<PathBuf>,
        size_bytes: u64,
        error: String,
    },
}

/// Shared with the unlock UI for one request only. A full queue or failed write leaves it unset.
pub(super) type SendReceipt = Arc<OnceLock<Instant>>;

async fn write_control(
    session: &VelaSession,
    msg: &ControlMessage,
    receipt: Option<SendReceipt>,
) -> Result<(), vela_transport::TransportError> {
    session.send_control(msg).await?;
    if let Some(receipt) = receipt {
        let _ = receipt.set(Instant::now());
    }
    Ok(())
}

enum OutboundCmd {
    Control(ControlMessage, Option<SendReceipt>),
    FastInput(FastInputPacket),
    AuthorizeIncomingFile {
        transfer_id: u64,
        offer: PendingFileOffer,
    },
    SendFile {
        transfer_id: u64,
        path: PathBuf,
        total_bytes: u64,
    },
    Disconnect,
}

/// Non-blocking handle to a running client connection slot.
#[derive(Clone)]
pub struct ViewerSlotHandle {
    tx: mpsc::Sender<OutboundCmd>,
    closed: Arc<AtomicBool>,
    cancel_notify: Arc<Notify>,
}

impl ViewerSlotHandle {
    pub fn send_control(&self, msg: ControlMessage) -> bool {
        self.send_control_with_receipt(msg, None)
    }

    pub(super) fn send_control_with_receipt(
        &self,
        msg: ControlMessage,
        receipt: Option<SendReceipt>,
    ) -> bool {
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        self.tx.try_send(OutboundCmd::Control(msg, receipt)).is_ok()
    }

    pub fn send_fast_input(&self, pkt: FastInputPacket) -> bool {
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        self.tx.try_send(OutboundCmd::FastInput(pkt)).is_ok()
    }

    /// Authorizes an accepted incoming `FileOffer` in the session's `PendingFileOfferRegistry`
    /// and sends `ControlMessage::FileResponse { accepted: true }` to the remote host.
    pub fn authorize_incoming_file(&self, transfer_id: u64, offer: PendingFileOffer) -> bool {
        if self.closed.load(Ordering::Relaxed)
            || offer.size_bytes == 0
            || offer.size_bytes > MAX_INCOMING_FILE_BYTES
        {
            return false;
        }
        self.tx
            .try_send(OutboundCmd::AuthorizeIncomingFile { transfer_id, offer })
            .is_ok()
    }

    /// Streams a local file to the remote host over QUIC `0x04` (`BIDI_STREAM_FILE_TRANSFER`)
    /// at background priority, emitting throttled `ControlMessage::FileProgress` updates.
    pub fn send_file(&self, transfer_id: u64, path: PathBuf, total_bytes: u64) -> bool {
        if self.closed.load(Ordering::Relaxed)
            || total_bytes == 0
            || total_bytes > MAX_INCOMING_FILE_BYTES
        {
            return false;
        }
        self.tx
            .try_send(OutboundCmd::SendFile {
                transfer_id,
                path,
                total_bytes,
            })
            .is_ok()
    }

    pub fn disconnect(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.cancel_notify.notify_waiters();
        let _ = self.tx.try_send(OutboundCmd::Disconnect);
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }
}

async fn wait_for_cancel(closed: &AtomicBool, cancel_notify: &Notify) {
    loop {
        let notified = cancel_notify.notified();
        if closed.load(Ordering::SeqCst) {
            return;
        }
        notified.await;
    }
}

/// Ensures persistent Ed25519 mTLS client identity directory is configured once for the process.
pub fn ensure_client_identity_configured() -> PathBuf {
    static INIT: OnceLock<PathBuf> = OnceLock::new();
    INIT.get_or_init(|| {
        let dir = crate::config::app_data_dir().join("client-identity");
        let _ = std::fs::create_dir_all(&dir);
        let _ = vela_transport::tls::set_client_identity_dir(Some(dir.clone()));
        dir
    })
    .clone()
}

/// Returns `true` when `remote_label` looks like a WAN, Tailscale (`100.x` / `fd7a:115c:a1e0::`),
/// or P2P route. Properly handles bracketed (`[240e::1]:47890`) and bare IPv6 literals.
pub fn is_likely_wan_remote(remote_label: &str) -> bool {
    let trimmed = remote_label.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains("p2p") {
        return true;
    }
    let (host, _) = crate::viewer::saved_hosts::split_host_port(&trimmed);
    if host == "localhost" {
        return false;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                !(v4.is_loopback() || v4.is_private() || v4.is_link_local())
            }
            std::net::IpAddr::V6(v6) => {
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    return !(mapped.is_loopback()
                        || mapped.is_private()
                        || mapped.is_link_local());
                }
                if v6.is_loopback() {
                    return false;
                }
                let segs = v6.segments();
                if segs[0] == 0xfd7a && segs[1] == 0x115c && segs[2] == 0xa1e0 {
                    return true;
                }
                let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
                let is_ula = (segs[0] & 0xfe00) == 0xfc00;
                !(is_link_local || is_ula)
            }
        };
    }
    true
}

fn now_unix_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

/// Spawns an asynchronous mTLS 1.3 QUIC client connection for `host` on `rt_handle`.
///
/// Media/control events are pushed into `on_event` directly from the async receive loops so
/// hot-path video/audio frames bypass the Win32 UI thread completely.
pub fn spawn_viewer_slot<F>(
    rt_handle: &tokio::runtime::Handle,
    slot_id: String,
    host: SavedHost,
    initial_target: ViewerDisplayTarget,
    initial_refresh_hz: u16,
    custom_relay_url: Option<String>,
    on_event: F,
) -> ViewerSlotHandle
where
    F: Fn(ClientSlotEvent) + Send + Sync + 'static,
{
    spawn_viewer_slot_with_downloads_dir(
        rt_handle,
        slot_id,
        host,
        initial_target,
        initial_refresh_hz,
        custom_relay_url,
        crate::config::default_downloads_dir(),
        on_event,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_viewer_slot_with_downloads_dir<F>(
    rt_handle: &tokio::runtime::Handle,
    slot_id: String,
    host: SavedHost,
    initial_target: ViewerDisplayTarget,
    initial_refresh_hz: u16,
    custom_relay_url: Option<String>,
    downloads_dir: PathBuf,
    on_event: F,
) -> ViewerSlotHandle
where
    F: Fn(ClientSlotEvent) + Send + Sync + 'static,
{
    ensure_client_identity_configured();

    let (tx, mut rx) = mpsc::channel::<OutboundCmd>(256);
    let closed = Arc::new(AtomicBool::new(false));
    let closed_bg = Arc::clone(&closed);
    let cancel_notify = Arc::new(Notify::new());
    let cancel_bg = Arc::clone(&cancel_notify);
    let cb = Arc::new(on_event);

    rt_handle.spawn(async move {
        let addrs = host.candidate_socket_addrs();
        let fp_opt = (!host.fingerprint.trim().is_empty()).then(|| host.fingerprint.clone());
        let p2p_opt =
            (!host.p2p_endpoint_id.trim().is_empty()).then(|| host.p2p_endpoint_id.clone());
        let relay_opt = custom_relay_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let connect_res = tokio::select! {
            biased;
            _ = wait_for_cancel(&closed_bg, &cancel_bg) => {
                cb(ClientSlotEvent::Disconnected {
                    slot_id,
                    kind: DisconnectKind::UserRequested,
                    reason: String::new(),
                });
                return;
            }
            res = vela_transport::connect_race_with_p2p_and_usb(
                &addrs,
                fp_opt.as_deref(),
                p2p_opt.as_deref(),
                p2p_opt.is_some(),
                relay_opt.as_deref(),
                None,
                Duration::from_secs(10),
            ) => res,
        };

        if closed_bg.load(Ordering::SeqCst) {
            if let Ok((sess, _, _)) = connect_res {
                sess.close();
            }
            cb(ClientSlotEvent::Disconnected {
                slot_id,
                kind: DisconnectKind::UserRequested,
                reason: String::new(),
            });
            return;
        }

        let (session, remote_label, observed_fp) = match connect_res {
            Ok(tuple) => tuple,
            Err(err) => {
                let reason = format!("{err}");
                let kind = classify_disconnect_reason(&reason, closed_bg.load(Ordering::Relaxed));
                cb(ClientSlotEvent::Disconnected {
                    slot_id,
                    kind,
                    reason,
                });
                return;
            }
        };

        let session = Arc::new(session);
        let pending_file_offers = PendingFileOfferRegistry::new();
        {
            let auth_offers = pending_file_offers.clone();
            session.set_file_transfer_authorizer(move |transfer_id, size_bytes| {
                auth_offers.is_authorized(transfer_id, size_bytes)
            });
        }
        let local_name = crate::pairing::detect_host_name();
        let client_id = format!("windows-{local_name}");
        let prefer_codec = preferred_client_video_codec();
        let token = (!host.pairing_token.trim().is_empty()).then(|| host.pairing_token.clone());

        let hello = ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: local_name,
            width: initial_target.width,
            height: initial_target.height,
            scale: initial_target.scale,
            orientation: initial_target.orientation,
            prefer_codec,
            pairing_token: token,
            client_id: Some(client_id),
        };
        let hello_send_res = tokio::select! {
            biased;
            _ = wait_for_cancel(&closed_bg, &cancel_bg) => {
                session.close();
                cb(ClientSlotEvent::Disconnected {
                    slot_id,
                    kind: DisconnectKind::UserRequested,
                    reason: String::new(),
                });
                return;
            }
            res = session.send_control(&hello) => res,
        };
        if let Err(err) = hello_send_res {
            session.close();
            let reason = format!("Hello failed: {err}");
            let kind = classify_disconnect_reason(&reason, closed_bg.load(Ordering::Relaxed));
            cb(ClientSlotEvent::Disconnected {
                slot_id,
                kind,
                reason,
            });
            return;
        }

        // Wait for explicit application-layer `HelloAck` from the remote host BEFORE emitting
        // `ClientSlotEvent::Connected` so rejected pairing tokens (`401: unauthorized`) or broken
        // handshakes NEVER flash "Connected" or persist unauthorized hosts.
        // Buffer any non-Disconnect outbound commands queued while awaiting `HelloAck` so they
        // are flushed in FIFO order once connected rather than silently dropped.
        let mut pre_ack_controls = Vec::new();
        let mut pending_outbound: VecDeque<OutboundCmd> = VecDeque::new();
        const MAX_PRE_ACK_OUTBOUND: usize = 256;
        let handshake_sleep = tokio::time::sleep(Duration::from_secs(8));
        tokio::pin!(handshake_sleep);
        let hello_ack = loop {
            if closed_bg.load(Ordering::SeqCst) {
                session.close();
                cb(ClientSlotEvent::Disconnected {
                    slot_id,
                    kind: DisconnectKind::UserRequested,
                    reason: String::new(),
                });
                return;
            }
            let wait_res = {
                let recv_fut = session.recv_control();
                tokio::pin!(recv_fut);
                loop {
                    tokio::select! {
                        biased;
                        _ = wait_for_cancel(&closed_bg, &cancel_bg) => {
                            session.close();
                            cb(ClientSlotEvent::Disconnected {
                                slot_id,
                                kind: DisconnectKind::UserRequested,
                                reason: String::new(),
                            });
                            return;
                        }
                        ctrl = &mut recv_fut => break Ok(ctrl),
                        _ = &mut handshake_sleep => break Err(()),
                        cmd = rx.recv() => {
                            match cmd {
                                Some(OutboundCmd::Disconnect) | None => {
                                    closed_bg.store(true, Ordering::SeqCst);
                                    session.close();
                                    cb(ClientSlotEvent::Disconnected {
                                        slot_id,
                                        kind: DisconnectKind::UserRequested,
                                        reason: String::new(),
                                    });
                                    return;
                                }
                                Some(other) => {
                                    if pending_outbound.len() >= MAX_PRE_ACK_OUTBOUND {
                                        // Prefer evicting oldest FastInput over Control commands when full.
                                        if let Some(pos) = pending_outbound
                                            .iter()
                                            .position(|c| matches!(c, OutboundCmd::FastInput(_)))
                                        {
                                            pending_outbound.remove(pos);
                                        } else if matches!(other, OutboundCmd::Control(..)) {
                                            pending_outbound.pop_front();
                                        } else {
                                            continue;
                                        }
                                    }
                                    pending_outbound.push_back(other);
                                }
                            }
                        }
                    }
                }
            };
            match wait_res {
                Ok(Ok(ack @ ControlMessage::HelloAck { .. })) => break ack,
                Ok(Ok(ControlMessage::Disconnect)) => {
                    session.close();
                    cb(ClientSlotEvent::Disconnected {
                        slot_id,
                        kind: DisconnectKind::RemoteClosed,
                        reason: "远程主机主动断开".to_string(),
                    });
                    return;
                }
                Ok(Ok(other)) => {
                    if pre_ack_controls.len() < 4 {
                        pre_ack_controls.push(other);
                    }
                }
                Ok(Err(err)) => {
                    session.close();
                    let reason = format!("{err}");
                    let kind =
                        classify_disconnect_reason(&reason, closed_bg.load(Ordering::Relaxed));
                    cb(ClientSlotEvent::Disconnected {
                        slot_id,
                        kind,
                        reason,
                    });
                    return;
                }
                Err(_) => {
                    session.close();
                    cb(ClientSlotEvent::Disconnected {
                        slot_id,
                        kind: DisconnectKind::NetworkLost,
                        reason: "应用层握手超时（未收到远程主机确认）".to_string(),
                    });
                    return;
                }
            }
        };

        if closed_bg.load(Ordering::SeqCst) {
            session.close();
            cb(ClientSlotEvent::Disconnected {
                slot_id,
                kind: DisconnectKind::UserRequested,
                reason: String::new(),
            });
            return;
        }

        // Application-layer peer confirmation (`HelloAck`) succeeded: now announce `Connected`
        // and deliver `HelloAck` + any pre-ack control frames.
        cb(ClientSlotEvent::Connected {
            slot_id: slot_id.clone(),
            remote_label,
            fingerprint: observed_fp,
        });
        cb(ClientSlotEvent::Control {
            slot_id: slot_id.clone(),
            msg: hello_ack,
        });
        for extra in pre_ack_controls {
            cb(ClientSlotEvent::Control {
                slot_id: slot_id.clone(),
                msg: extra,
            });
        }

        let caps = ControlMessage::ClientCapabilities {
            max_refresh_hz: initial_refresh_hz.clamp(30, 120),
            form_factor: "desktop-windows".to_string(),
            display_placement: "right".to_string(),
            supports_hevc_10bit: true,
            supports_hevc_444: false,
            supports_client_cursor: true,
            supports_stylus: false,
            supports_client_mic: false,
            color_primaries: Some("bt709".to_string()),
            color_transfer: Some("srgb".to_string()),
        };
        let _ = session.send_control(&caps).await;
        let ext_caps = ControlMessage::ProtocolExtensionCapabilities {
            version: PROTOCOL_EXTENSION_VERSION_V5,
            supports_desktop_state_v2: true,
            supports_display_geometry_v2: true,
        };
        let _ = session.send_control(&ext_caps).await;
        // Advertise vela-rtc over UniStreamKind::RtcCapabilities (0x09) so both macOS and Windows
        // Hosts activate vela-rtc AND push live `HostDirectEndpoints` (Global IPv6 / LAN / Tailscale)
        // while keeping legacy v0.6/v0.7 hosts 100% Stream-0 compatible.
        let _ = session
            .send_rtc_capabilities_stream(VelaSession::local_rtc_capabilities_header())
            .await;

        // Flush any outbound commands buffered while waiting for `HelloAck` in FIFO order.
        while let Some(cmd) = pending_outbound.pop_front() {
            if closed_bg.load(Ordering::SeqCst) {
                session.close();
                cb(ClientSlotEvent::Disconnected {
                    slot_id,
                    kind: DisconnectKind::UserRequested,
                    reason: String::new(),
                });
                return;
            }
            match cmd {
                OutboundCmd::Control(msg, receipt) => {
                    if let Err(err) = write_control(&session, &msg, receipt).await {
                        session.close();
                        let reason = format!("{err}");
                        let kind =
                            classify_disconnect_reason(&reason, closed_bg.load(Ordering::Relaxed));
                        cb(ClientSlotEvent::Disconnected {
                            slot_id,
                            kind,
                            reason,
                        });
                        return;
                    }
                }
                OutboundCmd::FastInput(pkt) => {
                    if session.send_fast_input(pkt).await.is_err() {
                        session.close();
                        cb(ClientSlotEvent::Disconnected {
                            slot_id,
                            kind: DisconnectKind::NetworkLost,
                            reason: "输入通道已关闭".to_string(),
                        });
                        return;
                    }
                }
                OutboundCmd::AuthorizeIncomingFile { transfer_id, offer } => {
                    let resp = incoming_file_response(
                        &pending_file_offers,
                        transfer_id,
                        offer,
                        &downloads_dir,
                        &slot_id,
                        &*cb,
                    );
                    if let Err(err) = session.send_control(&resp).await {
                        session.close();
                        let reason = format!("{err}");
                        let kind =
                            classify_disconnect_reason(&reason, closed_bg.load(Ordering::Relaxed));
                        cb(ClientSlotEvent::Disconnected {
                            slot_id,
                            kind,
                            reason,
                        });
                        return;
                    }
                }
                OutboundCmd::SendFile {
                    transfer_id,
                    path,
                    total_bytes,
                } => {
                    spawn_outbound_file_transfer(
                        Arc::clone(&session),
                        slot_id.clone(),
                        transfer_id,
                        path,
                        total_bytes,
                        Arc::clone(&cb),
                    );
                }
                OutboundCmd::Disconnect => {
                    closed_bg.store(true, Ordering::SeqCst);
                    let _ = session.send_control(&ControlMessage::Disconnect).await;
                    session.close();
                    cb(ClientSlotEvent::Disconnected {
                        slot_id,
                        kind: DisconnectKind::UserRequested,
                        reason: String::new(),
                    });
                    return;
                }
            }
        }

        let (disconnect_kind, disconnect_reason) = run_session_pumps(
            session,
            slot_id.clone(),
            &mut rx,
            closed_bg,
            cancel_bg,
            &cb,
            pending_file_offers,
            downloads_dir,
        )
        .await;
        cb(ClientSlotEvent::Disconnected {
            slot_id,
            kind: disconnect_kind,
            reason: disconnect_reason,
        });
    });

    ViewerSlotHandle {
        tx,
        closed,
        cancel_notify,
    }
}

fn spawn_outbound_file_transfer<F>(
    session: Arc<VelaSession>,
    slot_id: String,
    transfer_id: u64,
    path: PathBuf,
    total_bytes: u64,
    cb: Arc<F>,
) where
    F: Fn(ClientSlotEvent) + Send + Sync + 'static,
{
    tokio::spawn(async move {
        let start_msg = ControlMessage::FileProgress {
            transfer_id,
            bytes_done: 0,
            total_bytes,
            done: false,
            error: String::new(),
        };
        let _ = session.send_control(&start_msg).await;
        cb(ClientSlotEvent::Control {
            slot_id: slot_id.clone(),
            msg: start_msg,
        });

        let prog_sess = Arc::clone(&session);
        let prog_cb = Arc::clone(&cb);
        let prog_slot = slot_id.clone();
        let (prog_tx, mut prog_rx) = mpsc::channel::<ControlMessage>(32);
        let prog_forward = tokio::spawn(async move {
            while let Some(msg) = prog_rx.recv().await {
                let _ = prog_sess.send_control(&msg).await;
                prog_cb(ClientSlotEvent::Control {
                    slot_id: prog_slot.clone(),
                    msg,
                });
            }
        });

        let done_msg = match session
            .send_file_stream_with_progress(transfer_id, &path, move |bytes_done, total| {
                let _ = prog_tx.try_send(ControlMessage::FileProgress {
                    transfer_id,
                    bytes_done,
                    total_bytes: total,
                    done: false,
                    error: String::new(),
                });
            })
            .await
        {
            Ok((sent_bytes, _sha)) => ControlMessage::FileProgress {
                transfer_id,
                bytes_done: sent_bytes,
                total_bytes: sent_bytes,
                done: false, // 0x01 confirms staging. Only the receiver can confirm final save.
                error: String::new(),
            },
            Err(e) => ControlMessage::FileProgress {
                transfer_id,
                bytes_done: 0,
                total_bytes,
                done: true,
                error: e.to_string(),
            },
        };
        let _ = prog_forward.await;
        let _ = session.send_control(&done_msg).await;
        cb(ClientSlotEvent::Control {
            slot_id,
            msg: done_msg,
        });
    });
}

fn incoming_file_response(
    offers: &PendingFileOfferRegistry,
    transfer_id: u64,
    offer: PendingFileOffer,
    directory: &std::path::Path,
    slot_id: &str,
    cb: impl Fn(ClientSlotEvent),
) -> ControlMessage {
    let response = offers.response_for_offer(transfer_id, offer, directory);
    if let ControlMessage::FileResponse {
        accepted: false,
        ref reason,
        ..
    } = response
    {
        cb(ClientSlotEvent::FileReceived {
            slot_id: slot_id.into(),
            transfer_id,
            filename: String::new(),
            saved_path: None,
            size_bytes: 0,
            error: reason.clone(),
        });
    }
    response
}

#[allow(clippy::too_many_arguments)]
async fn run_session_pumps<F>(
    session: Arc<VelaSession>,
    slot_id: String,
    rx: &mut mpsc::Receiver<OutboundCmd>,
    closed: Arc<AtomicBool>,
    cancel_notify: Arc<Notify>,
    cb: &Arc<F>,
    pending_file_offers: PendingFileOfferRegistry,
    downloads_dir: PathBuf,
) -> (DisconnectKind, String)
where
    F: Fn(ClientSlotEvent) + Send + Sync + 'static,
{
    let sess_m = Arc::clone(&session);
    let cb_m = Arc::clone(cb);
    let id_m = slot_id.clone();
    let media_task = tokio::spawn(async move {
        while let Ok(media) = sess_m.recv_media().await {
            match media {
                ReceivedMedia::Video { header, payload } => {
                    cb_m(ClientSlotEvent::VideoFrame {
                        slot_id: id_m.clone(),
                        header,
                        payload,
                    });
                }
                ReceivedMedia::Still { header, payload } => {
                    cb_m(ClientSlotEvent::StillFrame {
                        slot_id: id_m.clone(),
                        header,
                        payload,
                    });
                }
                ReceivedMedia::Audio { header, payload } => {
                    cb_m(ClientSlotEvent::AudioFrame {
                        slot_id: id_m.clone(),
                        header,
                        payload,
                    });
                }
            }
        }
    });

    let sess_cur = Arc::clone(&session);
    let cb_cur = Arc::clone(cb);
    let id_cur = slot_id.clone();
    let cursor_task = tokio::spawn(async move {
        while let Ok((header, png)) = sess_cur.recv_cursor_update().await {
            cb_cur(ClientSlotEvent::CursorUpdate {
                slot_id: id_cur.clone(),
                header,
                png,
            });
        }
    });

    let sess_rtc = Arc::clone(&session);
    let cb_rtc = Arc::clone(cb);
    let id_rtc = slot_id.clone();
    let rtc_caps_task = tokio::spawn(async move {
        while let Ok(caps) = sess_rtc.recv_rtc_capabilities().await {
            cb_rtc(ClientSlotEvent::Control {
                slot_id: id_rtc.clone(),
                msg: caps.into_control_message(),
            });
        }
    });

    let sess_file = Arc::clone(&session);
    let cb_file = Arc::clone(cb);
    let id_file = slot_id.clone();
    let offers_file = pending_file_offers.clone();
    let dl_dir_file = downloads_dir.clone();
    let file_accept_task = tokio::spawn(async move {
        loop {
            if let Err(err) = crate::config::ensure_safe_directory_no_reparse(&dl_dir_file) {
                tracing::warn!(
                    "viewer refusing incoming file transfer into unsafe downloads dir {}: {err:#}",
                    dl_dir_file.display()
                );
                if sess_file.is_closed() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            match sess_file.accept_file_stream(&dl_dir_file).await {
                Ok((rx_id, temp_path, received, actual_sha)) => {
                    let dest_dir_commit = dl_dir_file.clone();
                    let offers_commit = offers_file.clone();
                    let temp_commit = temp_path.clone();
                    let (progress, saved_path, filename) =
                        match tokio::task::spawn_blocking(move || {
                            finalize_received_file_with_path(
                                rx_id,
                                &temp_commit,
                                received,
                                &actual_sha,
                                &dest_dir_commit,
                                &offers_commit,
                            )
                        })
                        .await
                        {
                            Ok(tuple) => tuple,
                            Err(e) => {
                                let _ = std::fs::remove_file(&temp_path);
                                (
                                    ControlMessage::FileProgress {
                                        transfer_id: rx_id,
                                        bytes_done: received,
                                        total_bytes: received,
                                        done: true,
                                        error: format!("file save task failed: {e}"),
                                    },
                                    None,
                                    String::new(),
                                )
                            }
                        };
                    let err_text = match &progress {
                        ControlMessage::FileProgress { error, .. } => error.clone(),
                        _ => String::new(),
                    };
                    cb_file(ClientSlotEvent::FileReceived {
                        slot_id: id_file.clone(),
                        transfer_id: rx_id,
                        filename,
                        saved_path,
                        size_bytes: received,
                        error: err_text,
                    });
                    let _ = sess_file.send_control(&progress).await;
                }
                Err(reason @ (TransportError::Io(_) | TransportError::FileTransfer(_))) => {
                    tracing::warn!(
                        "viewer rejected incoming file stream at transport boundary: {reason}"
                    );
                    if sess_file.is_closed() {
                        break;
                    }
                    continue;
                }
                Err(_) => break,
            }
        }
    });

    let mut ping_ticker = tokio::time::interval(Duration::from_secs(2));
    ping_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let (kind, reason) = 'pump: loop {
        let recv_fut = session.recv_control();
        tokio::pin!(recv_fut);
        loop {
            tokio::select! {
                biased;
                _ = wait_for_cancel(&closed, &cancel_notify) => {
                    let _ = tokio::time::timeout(
                        Duration::from_millis(250),
                        session.send_control(&ControlMessage::Disconnect),
                    )
                    .await;
                    break 'pump (DisconnectKind::UserRequested, String::new());
                }
                ctrl_res = &mut recv_fut => {
                    match ctrl_res {
                        Ok(msg) => {
                            if let ControlMessage::RtcMediaCapabilities {
                                version,
                                max_datagram_bytes,
                                fec_schemes,
                                adaptive_enabled,
                            } = &msg
                            {
                                session.set_peer_rtc_capabilities(
                                    *version,
                                    *max_datagram_bytes,
                                    *fec_schemes,
                                    *adaptive_enabled,
                                );
                            }
                            if let ControlMessage::FileProgress { transfer_id, error, .. } = &msg
                                && !error.is_empty()
                            {
                                pending_file_offers.remove(*transfer_id);
                            }
                            let is_bye = matches!(msg, ControlMessage::Disconnect);
                            cb(ClientSlotEvent::Control {
                                slot_id: slot_id.clone(),
                                msg,
                            });
                            if is_bye {
                                break 'pump (DisconnectKind::RemoteClosed, "远程主机主动断开".to_string());
                            }
                            break;
                        }
                        Err(err) => {
                            if closed.load(Ordering::Relaxed) {
                                break 'pump (DisconnectKind::UserRequested, String::new());
                            }
                            let reason = format!("{err}");
                            let kind = classify_disconnect_reason(&reason, false);
                            break 'pump (kind, reason);
                        }
                    }
                }
                cmd = rx.recv() => {
                    match cmd {
                        Some(OutboundCmd::Control(msg, receipt)) => {
                            if let Err(err) = write_control(&session, &msg, receipt).await {
                                let reason = format!("{err}");
                                let kind = classify_disconnect_reason(&reason, closed.load(Ordering::Relaxed));
                                break 'pump (kind, reason);
                            }
                        }
                        Some(OutboundCmd::FastInput(pkt)) => {
                            if session.send_fast_input(pkt).await.is_err() {
                                break 'pump (DisconnectKind::NetworkLost, "输入通道已关闭".to_string());
                            }
                        }
                        Some(OutboundCmd::AuthorizeIncomingFile { transfer_id, offer }) => {
                            let resp = incoming_file_response(&pending_file_offers, transfer_id, offer, &downloads_dir, &slot_id, &**cb);
                            if let Err(err) = session.send_control(&resp).await {
                                let reason = format!("{err}");
                                let kind = classify_disconnect_reason(
                                    &reason,
                                    closed.load(Ordering::Relaxed),
                                );
                                break 'pump (kind, reason);
                            }
                        }
                        Some(OutboundCmd::SendFile {
                            transfer_id,
                            path,
                            total_bytes,
                        }) => {
                            spawn_outbound_file_transfer(
                                Arc::clone(&session),
                                slot_id.clone(),
                                transfer_id,
                                path,
                                total_bytes,
                                Arc::clone(cb),
                            );
                        }
                        Some(OutboundCmd::Disconnect) | None => {
                            let _ = tokio::time::timeout(
                                Duration::from_millis(250),
                                session.send_control(&ControlMessage::Disconnect),
                            )
                            .await;
                            break 'pump (DisconnectKind::UserRequested, String::new());
                        }
                    }
                }
                _ = ping_ticker.tick() => {
                    let _ = session
                        .send_control(&ControlMessage::Ping { ts_us: now_unix_us() })
                        .await;
                }
            }
        }
    };

    closed.store(true, Ordering::SeqCst);
    session.close();
    media_task.abort();
    cursor_task.abort();
    rtc_caps_task.abort();
    file_accept_task.abort();
    (kind, reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer::display_planner::ViewerDisplayMode;
    use std::sync::Mutex;

    #[test]
    fn classifies_lan_vs_wan_remote_labels() {
        assert!(!is_likely_wan_remote("127.0.0.1:47890"));
        assert!(!is_likely_wan_remote("192.168.1.62:47890"));
        assert!(!is_likely_wan_remote("10.0.0.5:47890"));
        assert!(!is_likely_wan_remote("172.16.0.9:47890"));
        assert!(is_likely_wan_remote("100.95.127.57:47890"));
        assert!(is_likely_wan_remote("p2p:abcdef123456"));
        assert!(is_likely_wan_remote("8.8.8.8:47890"));
        assert!(!is_likely_wan_remote("[::1]:47890"));
        assert!(!is_likely_wan_remote("::1"));
        assert!(!is_likely_wan_remote("[fe80::1]:47890"));
        assert!(!is_likely_wan_remote("[fd00::1]:47890"));
        assert!(is_likely_wan_remote("[240e:390::1]:47890"));
        assert!(is_likely_wan_remote("240e:390::1"));
        assert!(is_likely_wan_remote("[fd7a:115c:a1e0::5]:47890"));
    }

    #[test]
    fn classifies_disconnect_reasons_accurately() {
        assert_eq!(
            classify_disconnect_reason(
                "control closed: unauthorized peer (401: unauthorized)",
                false
            ),
            DisconnectKind::PairingRejected
        );
        assert_eq!(
            classify_disconnect_reason("远程主机主动断开", false),
            DisconnectKind::RemoteClosed
        );
        assert_eq!(
            classify_disconnect_reason("connection lost: idle timeout", false),
            DisconnectKind::NetworkLost
        );
        assert_eq!(
            classify_disconnect_reason(
                "all candidate endpoints failed: 127.0.0.1:54010: TLS error: QUIC handshake timed out",
                false,
            ),
            DisconnectKind::NetworkLost
        );
        for reason in [
            "closed by peer: revoked (code 401)",
            "QUIC connection error: error 401",
            "401 unauthorized",
        ] {
            assert_eq!(
                classify_disconnect_reason(reason, false),
                DisconnectKind::PairingRejected,
                "{reason}"
            );
        }
        assert_eq!(
            classify_disconnect_reason("anything", true),
            DisconnectKind::UserRequested
        );
        assert!(is_session_handoff_disconnect(
            "closed by peer: server shutdown (code 0)"
        ));
        assert!(is_session_handoff_disconnect(
            "closed by peer: session handoff (code 0)"
        ));
        assert!(is_session_handoff_disconnect(
            "QUIC read error: connection lost (closed by peer: session handoff (code 0))"
        ));
        assert!(!is_session_handoff_disconnect(
            "connection lost: idle timeout"
        ));
        assert_eq!(
            SESSION_HANDOFF_RETRY_DELAYS_MS,
            [200, 450, 900, 1_800, 3_500, 6_000]
        );
    }

    #[tokio::test]
    async fn spawn_viewer_slot_gates_connected_on_hello_ack_and_surfaces_pairing_rejection() {
        use vela_protocol::{Orientation, VideoCodec};
        use vela_transport::VelaServer;

        let dir =
            std::env::temp_dir().join(format!("vela-client-conn-auth-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let server =
            Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), Some(&dir)).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let valid_token = server.pairing_token();

        let srv = Arc::clone(&server);
        let srv_task = tokio::spawn(async move {
            // Connection 1 (wrong token) is automatically rejected with 401: unauthorized inside
            // `VelaServer::accept()`. Only Connection 2 (valid token) yields `Some(sess)`!
            if let Some(sess) = srv.accept().await
                && let Ok(ControlMessage::Hello { prefer_codec, .. }) = sess.recv_control().await
            {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let _ = sess
                    .send_control(&ControlMessage::HelloAck {
                        protocol_version: PROTOCOL_VERSION,
                        host_name: "AuthHost".to_string(),
                        display_width: 1920,
                        display_height: 1080,
                        scale: 1,
                        orientation: Orientation::Landscape,
                        active_codec: prefer_codec,
                    })
                    .await;
                tokio::time::sleep(Duration::from_millis(200)).await;
                sess.close();
            }
        });

        let target = ViewerDisplayTarget {
            width: 1920,
            height: 1080,
            scale: 1,
            orientation: Orientation::Landscape,
        };

        // 1. Wrong pairing token MUST emit Disconnected(PairingRejected) and NEVER emit Connected.
        let events1 = Arc::new(Mutex::new(Vec::<String>::new()));
        let ev1_cb = Arc::clone(&events1);
        let (d1_tx, d1_rx) = tokio::sync::oneshot::channel::<DisconnectKind>();
        let d1_tx = Arc::new(Mutex::new(Some(d1_tx)));
        let host_bad = SavedHost {
            id: "bad-tok".into(),
            name: "AuthHost".into(),
            host_os: "windows".into(),
            lan_ip: "127.0.0.1".into(),
            tailscale_ip: String::new(),
            global_ipv6s: Vec::new(),
            port: addr.port(),
            fingerprint: fp.clone(),
            p2p_endpoint_id: String::new(),
            pairing_token: "wrong-token-0000".into(),
            display_mode: ViewerDisplayMode::Auto,
            preferred_refresh_hz: 60,
            audio_enabled: false,
            preferred_display_target: Some("primary".into()),
            last_connected_at: 0,
        };
        let _h1 = spawn_viewer_slot(
            &tokio::runtime::Handle::current(),
            "bad-tok".into(),
            host_bad,
            target,
            60,
            None,
            move |ev| match ev {
                ClientSlotEvent::Connected { .. } => {
                    ev1_cb.lock().unwrap().push("Connected".into());
                }
                ClientSlotEvent::Disconnected { kind, .. } => {
                    ev1_cb
                        .lock()
                        .unwrap()
                        .push(format!("Disconnected:{kind:?}"));
                    if let Some(tx) = d1_tx.lock().unwrap().take() {
                        let _ = tx.send(kind);
                    }
                }
                _ => {}
            },
        );
        let kind1 = tokio::time::timeout(Duration::from_secs(5), d1_rx)
            .await
            .expect("bad token disconnect within 5s")
            .unwrap();
        assert_eq!(kind1, DisconnectKind::PairingRejected);
        let log1 = events1.lock().unwrap().clone();
        assert!(
            !log1.iter().any(|e| e == "Connected"),
            "Must NEVER emit Connected before HelloAck / on 401 rejection; got {log1:?}"
        );

        // 2. Valid token -> Connected must arrive ONLY after HelloAck (not before ~250ms),
        //    followed by NetworkLost when server closes the session.
        let connected_at = Arc::new(Mutex::new(None::<tokio::time::Instant>));
        let conn_cb = Arc::clone(&connected_at);
        let (d2_tx, d2_rx) = tokio::sync::oneshot::channel::<DisconnectKind>();
        let d2_tx = Arc::new(Mutex::new(Some(d2_tx)));
        let t_start = tokio::time::Instant::now();
        let host_ok = SavedHost {
            id: "good-tok".into(),
            name: "AuthHost".into(),
            host_os: "windows".into(),
            lan_ip: "127.0.0.1".into(),
            tailscale_ip: String::new(),
            global_ipv6s: Vec::new(),
            port: addr.port(),
            fingerprint: fp,
            p2p_endpoint_id: String::new(),
            pairing_token: valid_token,
            display_mode: ViewerDisplayMode::Auto,
            preferred_refresh_hz: 60,
            audio_enabled: false,
            preferred_display_target: Some("primary".into()),
            last_connected_at: 0,
        };
        let _h2 = spawn_viewer_slot(
            &tokio::runtime::Handle::current(),
            "good-tok".into(),
            host_ok,
            target,
            60,
            None,
            move |ev| match ev {
                ClientSlotEvent::Connected { .. } => {
                    *conn_cb.lock().unwrap() = Some(tokio::time::Instant::now());
                }
                ClientSlotEvent::Disconnected { kind, .. } => {
                    if let Some(tx) = d2_tx.lock().unwrap().take() {
                        let _ = tx.send(kind);
                    }
                }
                _ => {}
            },
        );
        let kind2 = tokio::time::timeout(Duration::from_secs(5), d2_rx)
            .await
            .expect("valid session disconnect within 5s")
            .unwrap();
        let conn_ts = connected_at
            .lock()
            .unwrap()
            .expect("Connected should fire after HelloAck");
        assert!(
            conn_ts.duration_since(t_start) >= Duration::from_millis(200),
            "Connected fired prematurely before delayed HelloAck ({:?})",
            conn_ts.duration_since(t_start)
        );
        assert_eq!(kind2, DisconnectKind::NetworkLost);

        let _ = VideoCodec::Hevc;
        srv_task.abort();
        server.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn buffers_pre_hello_ack_outbound_commands_and_flushes_after_connected() {
        use vela_protocol::Orientation;
        use vela_transport::VelaServer;

        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let (received_tx, received_rx) = tokio::sync::oneshot::channel::<Vec<ControlMessage>>();
        let srv = Arc::clone(&server);
        let srv_task = tokio::spawn(async move {
            if let Some(sess) = srv.accept().await
                && let Ok(ControlMessage::Hello { prefer_codec, .. }) = sess.recv_control().await
            {
                // Hold HelloAck for 200ms while client queues outbound commands.
                tokio::time::sleep(Duration::from_millis(200)).await;
                let _ = sess
                    .send_control(&ControlMessage::HelloAck {
                        protocol_version: PROTOCOL_VERSION,
                        host_name: "BufferHost".to_string(),
                        display_width: 1920,
                        display_height: 1080,
                        scale: 1,
                        orientation: Orientation::Landscape,
                        active_codec: prefer_codec,
                    })
                    .await;
                let mut seen = Vec::new();
                for _ in 0..6 {
                    match tokio::time::timeout(Duration::from_secs(3), sess.recv_control()).await {
                        Ok(Ok(msg)) => {
                            let stop = matches!(msg, ControlMessage::AudioControl { .. });
                            seen.push(msg);
                            if stop {
                                break;
                            }
                        }
                        _ => break,
                    }
                }
                let _ = received_tx.send(seen);
                sess.close();
            }
        });

        let host = SavedHost {
            id: "pre-ack-slot".into(),
            name: "BufferHost".into(),
            host_os: "windows".into(),
            lan_ip: "127.0.0.1".into(),
            tailscale_ip: String::new(),
            global_ipv6s: Vec::new(),
            port: addr.port(),
            fingerprint: fp,
            p2p_endpoint_id: String::new(),
            pairing_token: String::new(),
            display_mode: ViewerDisplayMode::Auto,
            preferred_refresh_hz: 60,
            audio_enabled: false,
            preferred_display_target: Some("primary".into()),
            last_connected_at: 0,
        };
        let target = ViewerDisplayTarget {
            width: 1920,
            height: 1080,
            scale: 1,
            orientation: Orientation::Landscape,
        };
        let handle = spawn_viewer_slot(
            &tokio::runtime::Handle::current(),
            "pre-ack-slot".into(),
            host,
            target,
            60,
            None,
            |_| {},
        );
        // Queue outbound commands immediately while the handshake is still awaiting HelloAck.
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(handle.send_control(ControlMessage::RequestKeyframe));
        assert!(handle.send_control(ControlMessage::AudioControl { enabled: false }));

        let seen = tokio::time::timeout(Duration::from_secs(5), received_rx)
            .await
            .expect("server should receive flushed pre-HelloAck commands")
            .unwrap();
        assert!(
            seen.iter()
                .any(|m| matches!(m, ControlMessage::ClientCapabilities { .. })),
            "expected ClientCapabilities first, got {seen:?}"
        );
        assert!(
            seen.iter().any(|m| matches!(
                m,
                ControlMessage::ProtocolExtensionCapabilities {
                    version: PROTOCOL_EXTENSION_VERSION_V5,
                    ..
                }
            )),
            "expected ProtocolExtensionCapabilities v5 after ClientCapabilities, got {seen:?}"
        );
        let kf_idx = seen
            .iter()
            .position(|m| matches!(m, ControlMessage::RequestKeyframe))
            .expect("RequestKeyframe queued pre-HelloAck must be flushed, not dropped");
        let audio_idx = seen
            .iter()
            .position(|m| matches!(m, ControlMessage::AudioControl { enabled: false }))
            .expect("AudioControl queued pre-HelloAck must be flushed, not dropped");
        assert!(kf_idx < audio_idx, "FIFO order must be preserved");

        handle.disconnect();
        srv_task.abort();
        server.close();
    }

    #[tokio::test]
    async fn stalled_media_consumer_never_blocks_tokio_runtime_or_disconnect() {
        use crate::viewer::window::{MediaPushOutcome, ViewerMediaQueue};
        use std::sync::atomic::AtomicUsize;
        use vela_protocol::{Orientation, VIDEO_FLAG_KEYFRAME, VideoCodec};
        use vela_transport::VelaServer;

        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let (sent_done_tx, sent_done_rx) = tokio::sync::oneshot::channel::<()>();
        let srv = Arc::clone(&server);
        let srv_task = tokio::spawn(async move {
            if let Some(sess) = srv.accept().await
                && let Ok(ControlMessage::Hello { prefer_codec, .. }) = sess.recv_control().await
            {
                let _ = sess
                    .send_control(&ControlMessage::HelloAck {
                        protocol_version: PROTOCOL_VERSION,
                        host_name: "BurstHost".to_string(),
                        display_width: 1280,
                        display_height: 720,
                        scale: 1,
                        orientation: Orientation::Landscape,
                        active_codec: prefer_codec,
                    })
                    .await;
                // Stream 48 non-disposable video frames while client consumer never drains the 32-slot queue!
                for idx in 0..48u32 {
                    let hdr = VideoFrameHeader {
                        gop_id: 1,
                        frame_id: idx,
                        pts_us: u64::from(idx) * 16_666,
                        width: 1280,
                        height: 720,
                        codec: VideoCodec::H264,
                        flags: if idx == 0 { VIDEO_FLAG_KEYFRAME } else { 0 },
                    };
                    if sess
                        .send_video_frame(hdr, Bytes::from_static(b"\x00\x00\x00\x01\x41frame"))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                let _ = sent_done_tx.send(());
                tokio::time::sleep(Duration::from_secs(5)).await;
                sess.close();
            }
        });

        let media_queue = ViewerMediaQueue::new();
        let queue_cb = media_queue.clone();
        let frames_seen = Arc::new(AtomicUsize::new(0));
        let frames_cb = Arc::clone(&frames_seen);
        let kf_drops = Arc::new(AtomicUsize::new(0));
        let kf_cb = Arc::clone(&kf_drops);
        let (disc_tx, disc_rx) = tokio::sync::oneshot::channel::<DisconnectKind>();
        let disc_tx = Arc::new(Mutex::new(Some(disc_tx)));

        let host = SavedHost {
            id: "stall-slot".into(),
            name: "BurstHost".into(),
            host_os: "windows".into(),
            lan_ip: "127.0.0.1".into(),
            tailscale_ip: String::new(),
            global_ipv6s: Vec::new(),
            port: addr.port(),
            fingerprint: fp,
            p2p_endpoint_id: String::new(),
            pairing_token: String::new(),
            display_mode: ViewerDisplayMode::Auto,
            preferred_refresh_hz: 60,
            audio_enabled: false,
            preferred_display_target: Some("primary".into()),
            last_connected_at: 0,
        };
        let target = ViewerDisplayTarget {
            width: 1280,
            height: 720,
            scale: 1,
            orientation: Orientation::Landscape,
        };
        let handle = spawn_viewer_slot(
            &tokio::runtime::Handle::current(),
            "stall-slot".into(),
            host,
            target,
            60,
            None,
            move |ev| match ev {
                ClientSlotEvent::VideoFrame {
                    header, payload, ..
                } => {
                    frames_cb.fetch_add(1, Ordering::Relaxed);
                    if queue_cb.push_video(header, payload)
                        == MediaPushOutcome::DroppedNeedsKeyframe
                    {
                        kf_cb.fetch_add(1, Ordering::Relaxed);
                    }
                }
                ClientSlotEvent::Disconnected { kind, .. } => {
                    if let Some(tx) = disc_tx.lock().unwrap().take() {
                        let _ = tx.send(kind);
                    }
                }
                _ => {}
            },
        );

        // Wait until all 48 frames have been transmitted while consumer is completely stalled.
        tokio::time::timeout(Duration::from_secs(5), sent_done_rx)
            .await
            .expect("server sent 48 frames")
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while frames_seen.load(Ordering::Relaxed) < 40 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            frames_seen.load(Ordering::Relaxed) >= 40,
            "media_task must process 40+ frames without blocking on stalled consumer (got {})",
            frames_seen.load(Ordering::Relaxed)
        );
        assert!(
            kf_drops.load(Ordering::Relaxed) > 0,
            "expected non-blocking backpressure to signal keyframe recovery on full 32-slot queue"
        );

        // Disconnect MUST complete promptly even though media consumer never drained a single frame!
        handle.disconnect();
        let kind = tokio::time::timeout(Duration::from_secs(2), disc_rx)
            .await
            .expect("disconnect must not hang behind stalled media consumer")
            .unwrap();
        assert_eq!(kind, DisconnectKind::UserRequested);

        srv_task.abort();
        server.close();
    }

    #[tokio::test]
    async fn spawn_viewer_slot_cancels_in_flight_connect_immediately_without_hanging() {
        use vela_protocol::Orientation;

        // Bind a silent local UDP socket that never speaks QUIC; without immediate cancellation,
        // `connect_race_with_p2p_and_usb` would wait the full 10-second dial timeout.
        let blackhole = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let blackhole_port = blackhole.local_addr().unwrap().port();

        let target = ViewerDisplayTarget {
            width: 1920,
            height: 1080,
            scale: 1,
            orientation: Orientation::Landscape,
        };
        let host = SavedHost {
            id: "cancel-slot".into(),
            name: "SilentHost".into(),
            host_os: "windows".into(),
            lan_ip: "127.0.0.1".into(),
            tailscale_ip: String::new(),
            global_ipv6s: Vec::new(),
            port: blackhole_port,
            fingerprint: String::new(),
            p2p_endpoint_id: String::new(),
            pairing_token: String::new(),
            display_mode: ViewerDisplayMode::Auto,
            preferred_refresh_hz: 60,
            audio_enabled: false,
            preferred_display_target: Some("primary".into()),
            last_connected_at: 0,
        };

        let saw_connected = Arc::new(AtomicBool::new(false));
        let saw_connected_cb = Arc::clone(&saw_connected);
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<DisconnectKind>();
        let done_tx = Arc::new(Mutex::new(Some(done_tx)));

        let handle = spawn_viewer_slot(
            &tokio::runtime::Handle::current(),
            "cancel-slot".into(),
            host,
            target,
            60,
            None,
            move |ev| match ev {
                ClientSlotEvent::Connected { .. } => {
                    saw_connected_cb.store(true, Ordering::SeqCst);
                }
                ClientSlotEvent::Disconnected { kind, .. } => {
                    if let Some(tx) = done_tx.lock().unwrap().take() {
                        let _ = tx.send(kind);
                    }
                }
                _ => {}
            },
        );

        tokio::time::sleep(Duration::from_millis(30)).await;
        let cancel_started = tokio::time::Instant::now();
        handle.disconnect();
        assert!(handle.is_closed());

        let kind = tokio::time::timeout(Duration::from_secs(1), done_rx)
            .await
            .expect("in-flight connect must cancel well before the 10s dial timeout")
            .unwrap();
        assert_eq!(kind, DisconnectKind::UserRequested);
        assert!(
            cancel_started.elapsed() < Duration::from_millis(500),
            "cancellation took too long: {:?}",
            cancel_started.elapsed()
        );
        assert!(!saw_connected.load(Ordering::SeqCst));
        drop(blackhole);
    }

    #[tokio::test]
    async fn viewer_slot_bidirectional_file_transfer_auth_sha256_and_progress() {
        use sha2::{Digest, Sha256};
        use vela_protocol::Orientation;

        let tmp = std::env::temp_dir().join(format!(
            "vela-win-viewer-xfer-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dl_dir = tmp.join("downloads");
        let srv_dl_dir = tmp.join("srv_downloads");
        let cert_dir = tmp.join("cert");
        std::fs::create_dir_all(&dl_dir).unwrap();
        std::fs::create_dir_all(&srv_dl_dir).unwrap();
        std::fs::create_dir_all(&cert_dir).unwrap();

        let server = vela_transport::VelaServer::bind("127.0.0.1:0".parse().unwrap(), None)
            .expect("bind local test server");
        let port = server.local_addr().unwrap().port();
        let fp = server.fingerprint_hex().to_string();

        // Prepare host push file and expected SHA-256
        let host_payload = b"hello from remote host over QUIC 0x04!".repeat(256);
        let host_src = tmp.join("report.pdf");
        std::fs::write(&host_src, &host_payload).unwrap();
        let host_sha = format!("{:x}", Sha256::digest(&host_payload));

        // Pre-create report.pdf in downloads dir to prove collision-safe `report (1).pdf` naming!
        std::fs::write(dl_dir.join("report.pdf"), b"existing-do-not-overwrite").unwrap();

        // Prepare client upload file (> 1 MiB for throttled intermediate FileProgress)
        let cli_payload = vec![0xA5u8; 1_200_000];
        let cli_src = tmp.join("upload.bin");
        std::fs::write(&cli_src, &cli_payload).unwrap();
        let cli_sha = format!("{:x}", Sha256::digest(&cli_payload));

        let srv_dl_clone = srv_dl_dir.clone();
        let host_src_clone = host_src.clone();
        let host_src_bad = host_src.clone();
        let (srv_got_upload_tx, srv_got_upload_rx) =
            tokio::sync::oneshot::channel::<(u64, String)>();
        let (commit_tx, commit_rx) = tokio::sync::oneshot::channel();
        let (failed_tx, failed_rx) = tokio::sync::oneshot::channel();
        let (revoked_tx, revoked_rx) = tokio::sync::oneshot::channel();
        let (srv_unauth_err_tx, srv_unauth_err_rx) = tokio::sync::oneshot::channel::<bool>();

        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.expect("accept viewer");
            let hello = sess.recv_control().await.expect("recv hello");
            assert!(matches!(hello, ControlMessage::Hello { .. }));
            sess.send_control(&ControlMessage::HelloAck {
                protocol_version: PROTOCOL_VERSION,
                host_name: "TestHost".into(),
                display_width: 1280,
                display_height: 720,
                scale: 1,
                orientation: Orientation::Landscape,
                active_codec: vela_protocol::VideoCodec::Hevc,
            })
            .await
            .unwrap();

            // 1. Attempt unauthorized Host -> Viewer transfer (id 10): must be rejected!
            let unauth_failed = sess.send_file_stream(10, &host_src_clone).await.is_err();
            let _ = srv_unauth_err_tx.send(unauth_failed);

            // Wait for FileResponse(accepted=true) for transfer 11 and 12
            let mut got_11 = false;
            let mut got_12 = false;
            while !(got_11 && got_12) {
                match sess.recv_control().await.unwrap() {
                    ControlMessage::FileResponse {
                        transfer_id: 11,
                        accepted: true,
                        ..
                    } => {
                        got_11 = true;
                        sess.send_file_stream(11, &host_src_clone).await.unwrap();
                    }
                    ControlMessage::FileResponse {
                        transfer_id: 12,
                        accepted: true,
                        ..
                    } => {
                        got_12 = true;
                        sess.send_file_stream(12, &host_src_bad).await.unwrap();
                    }
                    _ => {}
                }
            }

            while !matches!(
                sess.recv_control().await.unwrap(),
                ControlMessage::FileResponse {
                    transfer_id: 13,
                    accepted: true,
                    ..
                }
            ) {}
            sess.send_control(&ControlMessage::FileProgress {
                transfer_id: 13,
                bytes_done: 0,
                total_bytes: 0,
                done: true,
                error: "source unavailable".into(),
            })
            .await
            .unwrap();
            failed_rx.await.unwrap();
            revoked_tx
                .send(sess.send_file_stream(13, &host_src_clone).await.is_err())
                .unwrap();

            // Accept outbound upload (id 20) from viewer
            let (rx_id, temp_path, size_bytes, actual_sha) =
                sess.accept_file_stream(&srv_dl_clone).await.unwrap();
            assert_eq!(rx_id, 20);
            let _ = srv_got_upload_tx.send((size_bytes, actual_sha.clone()));
            commit_rx.await.unwrap();
            let offers = PendingFileOfferRegistry::new();
            offers.register(
                rx_id,
                PendingFileOffer {
                    filename: "upload.bin".into(),
                    size_bytes,
                    expected_sha256: actual_sha.clone(),
                },
            );
            let receipt = crate::session::file_transfer::finalize_received_file_progress(
                rx_id,
                &temp_path,
                size_bytes,
                &actual_sha,
                &srv_dl_clone,
                &offers,
            );
            sess.send_control(&receipt).await.unwrap();
            while sess.recv_control().await.is_ok() {}
        });

        let host = SavedHost {
            id: "test-host".into(),
            name: "TestHost".into(),
            host_os: "windows".into(),
            lan_ip: "127.0.0.1".into(),
            tailscale_ip: String::new(),
            global_ipv6s: Vec::new(),
            port,
            fingerprint: fp,
            p2p_endpoint_id: String::new(),
            pairing_token: String::new(),
            display_mode: ViewerDisplayMode::Auto,
            preferred_refresh_hz: 60,
            audio_enabled: false,
            preferred_display_target: Some("primary".into()),
            last_connected_at: 0,
        };
        let target = ViewerDisplayTarget {
            width: 1280,
            height: 720,
            scale: 1,
            orientation: Orientation::Landscape,
        };

        let (conn_tx, conn_rx) = tokio::sync::oneshot::channel::<()>();
        let conn_tx = Arc::new(Mutex::new(Some(conn_tx)));
        type ReceivedFileLog = Arc<Mutex<Vec<(u64, Option<PathBuf>, String)>>>;
        type ProgressEventLog = Arc<Mutex<Vec<(u64, u64, u64, bool, String)>>>;
        let received_files: ReceivedFileLog = Arc::new(Mutex::new(Vec::new()));
        let received_files_cb = Arc::clone(&received_files);
        let progress_events: ProgressEventLog = Arc::new(Mutex::new(Vec::new()));
        let progress_cb = Arc::clone(&progress_events);

        let handle = spawn_viewer_slot_with_downloads_dir(
            &tokio::runtime::Handle::current(),
            "xfer-slot".into(),
            host,
            target,
            60,
            None,
            dl_dir.clone(),
            move |ev| match ev {
                ClientSlotEvent::Connected { .. } => {
                    if let Some(tx) = conn_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                }
                ClientSlotEvent::FileReceived {
                    transfer_id,
                    saved_path,
                    error,
                    ..
                } => {
                    received_files_cb
                        .lock()
                        .unwrap()
                        .push((transfer_id, saved_path, error));
                }
                ClientSlotEvent::Control {
                    msg:
                        ControlMessage::FileProgress {
                            transfer_id,
                            bytes_done,
                            total_bytes,
                            done,
                            error,
                        },
                    ..
                } => {
                    progress_cb.lock().unwrap().push((
                        transfer_id,
                        bytes_done,
                        total_bytes,
                        done,
                        error,
                    ));
                }
                _ => {}
            },
        );

        tokio::time::timeout(Duration::from_secs(5), conn_rx)
            .await
            .expect("connected")
            .unwrap();

        // 1. Verify unauthorized push failed closed
        let unauth_failed = tokio::time::timeout(Duration::from_secs(5), srv_unauth_err_rx)
            .await
            .expect("unauth result")
            .unwrap();
        assert!(unauth_failed, "unauthorized file stream must be rejected");

        // 2. Verify 512 MiB and 0-byte guards
        assert!(!handle.authorize_incoming_file(
            99,
            PendingFileOffer {
                filename: "huge.bin".into(),
                size_bytes: MAX_INCOMING_FILE_BYTES + 1,
                expected_sha256: String::new(),
            }
        ));
        assert!(!handle.send_file(98, cli_src.clone(), 0));
        assert!(!handle.send_file(97, cli_src.clone(), MAX_INCOMING_FILE_BYTES + 1));

        // 3. Authorize transfer 11 (valid SHA-256) and 12 (bad SHA-256)
        assert!(handle.authorize_incoming_file(
            11,
            PendingFileOffer {
                filename: "report.pdf".into(),
                size_bytes: host_payload.len() as u64,
                expected_sha256: host_sha.clone(),
            }
        ));
        assert!(handle.authorize_incoming_file(
            12,
            PendingFileOffer {
                filename: "corrupt.pdf".into(),
                size_bytes: host_payload.len() as u64,
                expected_sha256: "00".repeat(32),
            }
        ));

        // Wait for both FileReceived events
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while received_files.lock().unwrap().len() < 2 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let files = received_files.lock().unwrap().clone();
        assert_eq!(files.len(), 2);

        let f11 = files.iter().find(|(id, _, _)| *id == 11).unwrap();
        assert!(f11.2.is_empty(), "expected no error for 11, got {}", f11.2);
        let saved_11 = f11.1.as_ref().expect("expected saved_path for 11");
        assert_eq!(
            saved_11.file_name().unwrap().to_str().unwrap(),
            "report (1).pdf",
            "must use collision-safe naming without overwriting existing report.pdf"
        );
        assert_eq!(std::fs::read(saved_11).unwrap(), host_payload);
        assert_eq!(
            std::fs::read(dl_dir.join("report.pdf")).unwrap(),
            b"existing-do-not-overwrite"
        );

        let f12 = files.iter().find(|(id, _, _)| *id == 12).unwrap();
        assert!(f12.1.is_none(), "corrupt file must not be committed");
        assert!(
            f12.2.contains("SHA-256 mismatch"),
            "expected SHA-256 mismatch error, got {}",
            f12.2
        );
        assert!(!dl_dir.join("corrupt.pdf").exists());

        assert!(handle.authorize_incoming_file(
            13,
            PendingFileOffer {
                filename: "cancelled.txt".into(),
                size_bytes: host_payload.len() as u64,
                expected_sha256: host_sha,
            }
        ));
        tokio::time::timeout(Duration::from_secs(3), async {
            while !progress_events
                .lock()
                .unwrap()
                .iter()
                .any(|(id, _, _, _, err)| *id == 13 && !err.is_empty())
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        failed_tx.send(()).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(3), revoked_rx)
                .await
                .unwrap()
                .unwrap(),
            "remote failure must revoke receiver authorization"
        );
        assert!(!dl_dir.join("cancelled.txt").exists());

        // 4. Outbound Viewer -> Host transfer (id 20) with throttled FileProgress
        assert!(handle.send_file(20, cli_src.clone(), cli_payload.len() as u64));
        let (rx_size, rx_sha) = tokio::time::timeout(Duration::from_secs(5), srv_got_upload_rx)
            .await
            .expect("server received upload")
            .unwrap();
        assert_eq!(rx_size, cli_payload.len() as u64);
        assert_eq!(rx_sha, cli_sha);

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while !progress_events
            .lock()
            .unwrap()
            .iter()
            .any(|(tid, d, t, _, err)| *tid == 20 && *d == *t && err.is_empty())
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let progs = progress_events.lock().unwrap().clone();
        assert!(
            progs.iter().any(|(tid, d, t, done, err)| *tid == 20
                && !*done
                && *d > 0
                && *d < *t
                && err.is_empty()),
            "expected throttled intermediate FileProgress for 1.2 MiB upload: {progs:?}"
        );
        assert!(
            progs
                .iter()
                .any(|(tid, d, t, done, err)| *tid == 20 && *d == *t && !*done && err.is_empty()),
            "stream ACK must remain unconfirmed: {progs:?}"
        );
        assert!(!progs.iter().any(|(tid, _, _, done, _)| *tid == 20 && *done));
        commit_tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !progress_events
                .lock()
                .unwrap()
                .iter()
                .any(|(tid, d, t, done, err)| *tid == 20 && *done && *d == *t && err.is_empty())
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("remote commit receipt");
        assert_eq!(
            std::fs::read(srv_dl_dir.join("upload.bin")).unwrap(),
            cli_payload
        );

        // 5. Disconnect cleans up and subsequent sends return false
        handle.disconnect();
        assert!(!handle.send_file(21, cli_src, 1024));
        assert!(!handle.authorize_incoming_file(
            22,
            PendingFileOffer {
                filename: "x.txt".into(),
                size_bytes: 10,
                expected_sha256: String::new(),
            }
        ));

        srv_task.abort();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
