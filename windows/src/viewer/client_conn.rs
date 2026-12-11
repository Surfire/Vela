//! Direct Rust `vela-transport` client connection runner for Windows Desktop Viewer.
//!
//! Zero FFI, zero polling: binds a persistent Ed25519 client identity in
//! `%LOCALAPPDATA%\Vela\client-identity\`, races LAN/Tailscale/P2P connections via
//! `connect_race_with_p2p`, runs concurrent control/video/still/audio/cursor receive tasks,
//! and dispatches outbound control + 120Hz `FastInputPacket` (QUIC datagram-first).

use crate::viewer::display_planner::ViewerDisplayTarget;
use crate::viewer::saved_hosts::SavedHost;
use crate::viewer::video_decoder::preferred_client_video_codec;
use bytes::Bytes;
use std::path::PathBuf;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use vela_protocol::{
    AudioFrameHeader, ControlMessage, CursorUpdateHeader, FastInputPacket, PROTOCOL_VERSION,
    StillFrameHeader, VideoFrameHeader,
};
use vela_transport::{ReceivedMedia, VelaSession};

/// Media or control event emitted by a live [`ViewerClientSlot`].
#[derive(Debug)]
pub enum ClientSlotEvent {
    Connected {
        slot_id: String,
        remote_label: String,
        fingerprint: String,
    },
    Disconnected {
        slot_id: String,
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
}

enum OutboundCmd {
    Control(ControlMessage),
    FastInput(FastInputPacket),
    Disconnect,
}

/// Non-blocking handle to a running client connection slot.
#[derive(Clone)]
pub struct ViewerSlotHandle {
    tx: mpsc::Sender<OutboundCmd>,
    closed: Arc<AtomicBool>,
}

impl ViewerSlotHandle {
    pub fn send_control(&self, msg: ControlMessage) -> bool {
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        self.tx.try_send(OutboundCmd::Control(msg)).is_ok()
    }

    pub fn send_fast_input(&self, pkt: FastInputPacket) -> bool {
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        self.tx.try_send(OutboundCmd::FastInput(pkt)).is_ok()
    }

    pub fn disconnect(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let _ = self.tx.try_send(OutboundCmd::Disconnect);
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

/// Returns `true` when `remote_label` looks like a WAN, Tailscale (`100.x`), or P2P route.
pub fn is_likely_wan_remote(remote_label: &str) -> bool {
    let trimmed = remote_label.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains("p2p") {
        return true;
    }
    let ip = trimmed
        .split(':')
        .next()
        .unwrap_or(&trimmed)
        .trim_matches(['[', ']']);
    if ip == "localhost"
        || ip == "::1"
        || ip.starts_with("127.")
        || ip.starts_with("192.168.")
        || ip.starts_with("10.")
    {
        return false;
    }
    if let Some(rest) = ip.strip_prefix("172.")
        && let Some(second_str) = rest.split('.').next()
        && let Ok(second) = second_str.parse::<u8>()
        && (16..=31).contains(&second)
    {
        return false;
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
    ensure_client_identity_configured();

    let (tx, mut rx) = mpsc::channel::<OutboundCmd>(256);
    let closed = Arc::new(AtomicBool::new(false));
    let closed_bg = Arc::clone(&closed);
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

        let connect_res = vela_transport::connect_race_with_p2p_and_usb(
            &addrs,
            fp_opt.as_deref(),
            p2p_opt.as_deref(),
            p2p_opt.is_some(),
            relay_opt.as_deref(),
            None,
            Duration::from_secs(10),
        )
        .await;

        if closed_bg.load(Ordering::SeqCst) {
            if let Ok((sess, _, _)) = connect_res {
                sess.close();
            }
            return;
        }

        let (session, remote_label, observed_fp) = match connect_res {
            Ok(tuple) => tuple,
            Err(err) => {
                cb(ClientSlotEvent::Disconnected {
                    slot_id,
                    reason: format!("{err}"),
                });
                return;
            }
        };

        let session = Arc::new(session);
        cb(ClientSlotEvent::Connected {
            slot_id: slot_id.clone(),
            remote_label,
            fingerprint: observed_fp,
        });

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
        if let Err(err) = session.send_control(&hello).await {
            session.close();
            cb(ClientSlotEvent::Disconnected {
                slot_id,
                reason: format!("Hello failed: {err}"),
            });
            return;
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

        let disconnect_reason =
            run_session_pumps(session, slot_id.clone(), &mut rx, closed_bg, &cb).await;
        cb(ClientSlotEvent::Disconnected {
            slot_id,
            reason: disconnect_reason,
        });
    });

    ViewerSlotHandle { tx, closed }
}

async fn run_session_pumps<F>(
    session: Arc<VelaSession>,
    slot_id: String,
    rx: &mut mpsc::Receiver<OutboundCmd>,
    closed: Arc<AtomicBool>,
    cb: &Arc<F>,
) -> String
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

    let mut ping_ticker = tokio::time::interval(Duration::from_secs(2));
    ping_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let reason = loop {
        tokio::select! {
            ctrl_res = session.recv_control() => {
                match ctrl_res {
                    Ok(msg) => {
                        let is_bye = matches!(msg, ControlMessage::Disconnect);
                        cb(ClientSlotEvent::Control {
                            slot_id: slot_id.clone(),
                            msg,
                        });
                        if is_bye {
                            break "远程主机主动断开".to_string();
                        }
                    }
                    Err(err) => {
                        break if closed.load(Ordering::Relaxed) {
                            String::new()
                        } else {
                            format!("{err}")
                        };
                    }
                }
            }
            cmd = rx.recv() => {
                match cmd {
                    Some(OutboundCmd::Control(msg)) => {
                        if let Err(err) = session.send_control(&msg).await {
                            break format!("{err}");
                        }
                    }
                    Some(OutboundCmd::FastInput(pkt)) => {
                        if session.send_fast_input(pkt).await.is_err() {
                            break "输入通道已关闭".to_string();
                        }
                    }
                    Some(OutboundCmd::Disconnect) | None => {
                        let _ = session.send_control(&ControlMessage::Disconnect).await;
                        break String::new();
                    }
                }
            }
            _ = ping_ticker.tick() => {
                let _ = session
                    .send_control(&ControlMessage::Ping { ts_us: now_unix_us() })
                    .await;
            }
        }
    };

    closed.store(true, Ordering::SeqCst);
    session.close();
    media_task.abort();
    cursor_task.abort();
    reason
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_lan_vs_wan_remote_labels() {
        assert!(!is_likely_wan_remote("127.0.0.1:47890"));
        assert!(!is_likely_wan_remote("192.168.1.62:47890"));
        assert!(!is_likely_wan_remote("10.0.0.5:47890"));
        assert!(!is_likely_wan_remote("172.16.0.9:47890"));
        assert!(is_likely_wan_remote("100.95.127.57:47890"));
        assert!(is_likely_wan_remote("p2p:abcdef123456"));
        assert!(is_likely_wan_remote("8.8.8.8:47890"));
    }
}
