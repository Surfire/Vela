//! Async QUIC session controller over `vela_transport::VelaServer`.
//!
//! Handles `Hello` -> `HelloAck` + `HostCapabilities`, input dispatch, `SwitchSpace`,
//! `PinchZoom`, window management, SHA-256 loop-free clipboard text/image sync,
//! `AudioControl`, `FileOffer`/`FileResponse` streaming reception, and ABR telemetry.

use crate::display::DisplayModeStatus;
use crate::updater::sha256_hex_bytes;
use anyhow::Result;
use base64::Engine as _;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tracing::{info, warn};
use vela_protocol::{ControlMessage, InputEvent, Orientation, PROTOCOL_VERSION, WindowInfo};
use vela_transport::{AbrController, VelaServer, VelaSession};

/// Maximum incoming file transfer size accepted automatically (512 MiB).
pub const MAX_INCOMING_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum decoded clipboard image size (16 MiB).
pub const MAX_CLIPBOARD_IMAGE_BYTES: usize = 16 * 1024 * 1024;

/// Live snapshot of the Windows host session status pushed to Tray & WebView2 UI.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct SessionStatusSnapshot {
    pub connected: bool,
    pub client_name: String,
    pub remote_addr: String,
    pub rtt_ms: u32,
    pub bitrate_kbps: u32,
    pub audio_streaming: bool,
}

/// Platform backend interface injected into `SessionController` (real Win32 on Windows, mockable in tests).
pub trait HostPlatform: Send + Sync + 'static {
    fn host_name(&self) -> String;
    fn p2p_endpoint_id(&self) -> String;
    fn downloads_dir(&self) -> PathBuf;
    fn display_status(&self) -> DisplayModeStatus;
    fn clipboard_sync_enabled(&self) -> bool;
    fn inject_input(&self, event: &InputEvent);
    fn switch_space(&self, direction: i8);
    fn pinch_zoom(&self, scale_delta: f32, x_norm: f32, y_norm: f32);
    fn list_windows(&self) -> Vec<WindowInfo>;
    fn pull_window(&self, window_id: u32);
    fn return_window(&self, window_id: u32);
    fn return_all_windows(&self);
    fn focus_window(&self, window_id: u32);
    fn set_clipboard_text(&self, text: &str);
    fn set_clipboard_image(&self, mime: &str, bytes: &[u8]);
    fn set_audio_enabled(&self, enabled: bool);
    fn request_keyframe(&self);
}

/// SHA-256 content-hash deduplicator preventing bidirectional clipboard echo loops.
#[derive(Default)]
pub struct ClipboardDedup {
    last_text_hash: Option<String>,
    last_image_hash: Option<String>,
}

impl ClipboardDedup {
    /// Returns `true` if `text` is new and records its SHA-256 hash; `false` if duplicate.
    pub fn record_text(&mut self, text: &str) -> bool {
        let hash = sha256_hex_bytes(text.as_bytes());
        if self.last_text_hash.as_deref() == Some(hash.as_str()) {
            return false;
        }
        self.last_text_hash = Some(hash);
        true
    }

    /// Returns `true` if `content_hash` (or computed SHA-256 of `bytes`) is new and records it.
    pub fn record_image(&mut self, content_hash: &str, bytes: &[u8]) -> bool {
        let norm =
            if content_hash.len() == 64 && content_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                content_hash.to_ascii_lowercase()
            } else {
                sha256_hex_bytes(bytes)
            };
        if self.last_image_hash.as_deref() == Some(norm.as_str()) {
            return false;
        }
        self.last_image_hash = Some(norm);
        true
    }
}

/// Sanitizes an incoming file offer filename to a safe leaf name without path traversal.
pub fn sanitize_offer_filename(raw: &str) -> Option<String> {
    let leaf = raw
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")?;
    let cleaned: String = leaf
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'..='\x1f' => '_',
            other => other,
        })
        .take(180)
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Runs the QUIC accept loop for `server`, serving one active Android client session at a time.
pub async fn run_server_loop(
    server: Arc<VelaServer>,
    platform: Arc<dyn HostPlatform>,
    status_tx: watch::Sender<SessionStatusSnapshot>,
) {
    while let Some(session) = server.accept().await {
        let session = Arc::new(session);
        let platform_clone = Arc::clone(&platform);
        let status_clone = status_tx.clone();
        if let Err(err) = handle_session(session, platform_clone, status_clone).await {
            warn!("Vela session ended: {err}");
        }
        let _ = status_tx.send(SessionStatusSnapshot::default());
    }
}

/// Drives one connected `VelaSession` until disconnect or transport close.
pub async fn handle_session(
    session: Arc<VelaSession>,
    platform: Arc<dyn HostPlatform>,
    status_tx: watch::Sender<SessionStatusSnapshot>,
) -> Result<()> {
    let remote_addr = session.remote_address().to_string();
    let dedup = Arc::new(Mutex::new(ClipboardDedup::default()));
    let initial_bitrate_kbps = 20_000u32;
    let mut abr = AbrController::new(initial_bitrate_kbps);
    let mut pending_offers: HashMap<u64, (String, String)> = HashMap::new();
    let mut status = SessionStatusSnapshot {
        connected: true,
        client_name: String::new(),
        remote_addr,
        rtt_ms: 0,
        bitrate_kbps: initial_bitrate_kbps,
        audio_streaming: false,
    };
    let _ = status_tx.send(status.clone());

    loop {
        let msg = match session.recv_control().await {
            Ok(m) => m,
            Err(_) => break,
        };

        match msg {
            ControlMessage::Hello {
                protocol_version: _,
                client_name,
                prefer_codec,
                ..
            } => {
                let disp = platform.display_status();
                let orientation = if disp.width >= disp.height {
                    Orientation::Landscape
                } else {
                    Orientation::Portrait
                };
                let active_codec = prefer_codec;
                status.client_name = client_name.clone();
                let _ = status_tx.send(status.clone());

                session
                    .send_control(&ControlMessage::HelloAck {
                        protocol_version: PROTOCOL_VERSION,
                        host_name: platform.host_name(),
                        display_width: disp.width,
                        display_height: disp.height,
                        scale: disp.scale,
                        orientation,
                        active_codec,
                    })
                    .await?;

                session
                    .send_control(&ControlMessage::HostCapabilities {
                        host_os: "windows".to_string(),
                        audio_supported: true,
                        p2p_endpoint_id: platform.p2p_endpoint_id(),
                        file_transfer_supported: true,
                    })
                    .await?;
                info!(
                    "Vela Windows session handshake complete with client '{}'",
                    client_name
                );
            }
            ControlMessage::Input(event) => {
                platform.inject_input(&event);
            }
            ControlMessage::SwitchSpace { direction } => {
                platform.switch_space(direction);
            }
            ControlMessage::PinchZoom {
                scale_delta,
                x_norm,
                y_norm,
            } => {
                platform.pinch_zoom(scale_delta, x_norm, y_norm);
            }
            ControlMessage::WindowListRequest => {
                let windows = platform.list_windows();
                session
                    .send_control(&ControlMessage::WindowListResponse { windows })
                    .await?;
            }
            ControlMessage::PullWindow { window_id } => {
                platform.pull_window(window_id);
            }
            ControlMessage::ReturnWindow { window_id } => {
                platform.return_window(window_id);
            }
            ControlMessage::ReturnAllWindows => {
                platform.return_all_windows();
            }
            ControlMessage::FocusWindow { window_id } => {
                platform.focus_window(window_id);
            }
            ControlMessage::ClipboardPush { text } => {
                if platform.clipboard_sync_enabled() && !text.is_empty() {
                    let should_apply = dedup
                        .lock()
                        .map(|mut d| d.record_text(&text))
                        .unwrap_or(false);
                    if should_apply {
                        platform.set_clipboard_text(&text);
                    }
                }
            }
            ControlMessage::ClipboardImage {
                mime,
                data_base64,
                content_hash,
            } => {
                if platform.clipboard_sync_enabled()
                    && let Ok(bytes) =
                        base64::engine::general_purpose::STANDARD.decode(&data_base64)
                    && !bytes.is_empty()
                    && bytes.len() <= MAX_CLIPBOARD_IMAGE_BYTES
                {
                    let should_apply = dedup
                        .lock()
                        .map(|mut d| d.record_image(&content_hash, &bytes))
                        .unwrap_or(false);
                    if should_apply {
                        platform.set_clipboard_image(&mime, &bytes);
                    }
                }
            }
            ControlMessage::AudioControl { enabled } => {
                platform.set_audio_enabled(enabled);
                status.audio_streaming = enabled;
                let _ = status_tx.send(status.clone());
            }
            ControlMessage::RequestKeyframe => {
                platform.request_keyframe();
            }
            ControlMessage::SetOrientation { .. } => {
                let disp = platform.display_status();
                let orientation = if disp.width >= disp.height {
                    Orientation::Landscape
                } else {
                    Orientation::Portrait
                };
                session
                    .send_control(&ControlMessage::DisplayChanged {
                        width: disp.width,
                        height: disp.height,
                        scale: disp.scale,
                        orientation,
                    })
                    .await?;
            }
            ControlMessage::FileOffer {
                transfer_id,
                filename,
                size_bytes,
                sha256_hex,
            } => {
                let Some(safe_name) = sanitize_offer_filename(&filename) else {
                    session
                        .send_control(&ControlMessage::FileResponse {
                            transfer_id,
                            accepted: false,
                            reason: "invalid filename".to_string(),
                        })
                        .await?;
                    continue;
                };
                if size_bytes > MAX_INCOMING_FILE_BYTES {
                    session
                        .send_control(&ControlMessage::FileResponse {
                            transfer_id,
                            accepted: false,
                            reason: "file exceeds 512 MiB safety limit".to_string(),
                        })
                        .await?;
                    continue;
                }
                pending_offers.insert(transfer_id, (safe_name.clone(), sha256_hex.clone()));
                session
                    .send_control(&ControlMessage::FileResponse {
                        transfer_id,
                        accepted: true,
                        reason: String::new(),
                    })
                    .await?;

                let session_xfer = Arc::clone(&session);
                let dest_dir = platform.downloads_dir();
                let expected_sha = sha256_hex.trim().to_ascii_lowercase();
                tokio::spawn(async move {
                    match session_xfer.accept_file_stream(&dest_dir).await {
                        Ok((rx_id, temp_path, received, actual_sha)) => {
                            let hash_ok = expected_sha.is_empty() || actual_sha == expected_sha;
                            let final_err = if !hash_ok {
                                let _ = std::fs::remove_file(&temp_path);
                                format!(
                                    "SHA-256 mismatch: expected {expected_sha}, got {actual_sha}"
                                )
                            } else {
                                let final_path = dest_dir.join(&safe_name);
                                if let Err(e) = std::fs::rename(&temp_path, &final_path) {
                                    let _ = std::fs::remove_file(&temp_path);
                                    format!("failed to save file: {e}")
                                } else {
                                    String::new()
                                }
                            };
                            let _ = session_xfer
                                .send_control(&ControlMessage::FileProgress {
                                    transfer_id: rx_id,
                                    bytes_done: received,
                                    total_bytes: size_bytes,
                                    done: final_err.is_empty(),
                                    error: final_err,
                                })
                                .await;
                        }
                        Err(err) => {
                            let _ = session_xfer
                                .send_control(&ControlMessage::FileProgress {
                                    transfer_id,
                                    bytes_done: 0,
                                    total_bytes: size_bytes,
                                    done: false,
                                    error: err.to_string(),
                                })
                                .await;
                        }
                    }
                });
            }
            ControlMessage::FileResponse { transfer_id, .. } => {
                pending_offers.remove(&transfer_id);
            }
            ControlMessage::Ping { ts_us } => {
                let rtt = session.rtt();
                let rtt_us = rtt.as_micros().min(u32::MAX as u128) as u32;
                let action = abr.on_sample(rtt, false);
                status.rtt_ms = (rtt_us / 1000).max(1);
                status.bitrate_kbps = action.target_bitrate_kbps;
                let _ = status_tx.send(status.clone());
                session
                    .send_control(&ControlMessage::Pong {
                        ts_us,
                        rtt_us,
                        fps: action.target_fps,
                        bitrate_kbps: action.target_bitrate_kbps,
                    })
                    .await?;
            }
            ControlMessage::Disconnect => {
                session.close();
                break;
            }
            _ => {}
        }
    }

    platform.set_audio_enabled(false);
    // Give peer brief grace for any trailing control ack before dropping.
    tokio::time::sleep(Duration::from_millis(10)).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use vela_protocol::VideoCodec;
    use vela_transport::connect_race;

    struct MockPlatform {
        inputs: Mutex<Vec<InputEvent>>,
        spaces: Mutex<Vec<i8>>,
        zooms: Mutex<Vec<f32>>,
        clip_texts: Mutex<Vec<String>>,
        clip_images: Mutex<Vec<(String, Vec<u8>)>>,
        audio_on: AtomicBool,
        pulled: Mutex<Vec<u32>>,
        downloads: PathBuf,
    }

    impl MockPlatform {
        fn new() -> Self {
            Self {
                inputs: Mutex::new(Vec::new()),
                spaces: Mutex::new(Vec::new()),
                zooms: Mutex::new(Vec::new()),
                clip_texts: Mutex::new(Vec::new()),
                clip_images: Mutex::new(Vec::new()),
                audio_on: AtomicBool::new(false),
                pulled: Mutex::new(Vec::new()),
                downloads: std::env::temp_dir().join("vela-win-mock-downloads"),
            }
        }
    }

    impl HostPlatform for MockPlatform {
        fn host_name(&self) -> String {
            "WIN-TEST".into()
        }
        fn p2p_endpoint_id(&self) -> String {
            "p2p-win-01".into()
        }
        fn downloads_dir(&self) -> PathBuf {
            self.downloads.clone()
        }
        fn display_status(&self) -> DisplayModeStatus {
            DisplayModeStatus {
                has_virtual_display: true,
                active_monitor_name: "SudoMaker Virtual Display".into(),
                width: 1920,
                height: 1080,
                scale: 1,
            }
        }
        fn clipboard_sync_enabled(&self) -> bool {
            true
        }
        fn inject_input(&self, event: &InputEvent) {
            self.inputs.lock().unwrap().push(event.clone());
        }
        fn switch_space(&self, direction: i8) {
            self.spaces.lock().unwrap().push(direction);
        }
        fn pinch_zoom(&self, scale_delta: f32, _x: f32, _y: f32) {
            self.zooms.lock().unwrap().push(scale_delta);
        }
        fn list_windows(&self) -> Vec<WindowInfo> {
            vec![WindowInfo {
                window_id: 101,
                pid: 4242,
                app_name: "Code".into(),
                bundle_id: "code.exe".into(),
                title: "Vela - Visual Studio Code".into(),
                display_index: 0,
                is_on_virtual_display: true,
            }]
        }
        fn pull_window(&self, window_id: u32) {
            self.pulled.lock().unwrap().push(window_id);
        }
        fn return_window(&self, _window_id: u32) {}
        fn return_all_windows(&self) {}
        fn focus_window(&self, _window_id: u32) {}
        fn set_clipboard_text(&self, text: &str) {
            self.clip_texts.lock().unwrap().push(text.to_string());
        }
        fn set_clipboard_image(&self, mime: &str, bytes: &[u8]) {
            self.clip_images
                .lock()
                .unwrap()
                .push((mime.to_string(), bytes.to_vec()));
        }
        fn set_audio_enabled(&self, enabled: bool) {
            self.audio_on.store(enabled, Ordering::SeqCst);
        }
        fn request_keyframe(&self) {}
    }

    #[test]
    fn sanitize_offer_filename_blocks_traversal() {
        assert_eq!(
            sanitize_offer_filename("../../evil/report.pdf"),
            Some("report.pdf".to_string())
        );
        assert_eq!(
            sanitize_offer_filename("C:\\Users\\demo\\photo:1.png"),
            Some("photo_1.png".to_string())
        );
        assert_eq!(sanitize_offer_filename(".."), None);
        assert_eq!(sanitize_offer_filename("   "), None);
    }

    #[test]
    fn clipboard_dedup_prevents_loops() {
        let mut dedup = ClipboardDedup::default();
        assert!(dedup.record_text("hello"));
        assert!(!dedup.record_text("hello"));
        assert!(dedup.record_text("world"));

        let png = b"\x89PNG\r\n\x1a\nfake";
        assert!(dedup.record_image("", png));
        assert!(!dedup.record_image("", png));
    }

    #[tokio::test]
    async fn full_quic_windows_session_handshake_and_dispatch() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let platform = Arc::new(MockPlatform::new());
        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());

        let server_ref = Arc::clone(&server);
        let plat_ref = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            let sess = Arc::new(server_ref.accept().await.expect("accept"));
            handle_session(sess, plat_ref, status_tx).await.unwrap();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect");

        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Pixel".into(),
                width: 1080,
                height: 2400,
                scale: 2,
                orientation: Orientation::Portrait,
                prefer_codec: VideoCodec::H264,
            })
            .await
            .unwrap();

        let ack = client.recv_control().await.unwrap();
        assert!(matches!(
            ack,
            ControlMessage::HelloAck {
                host_name,
                display_width: 1920,
                display_height: 1080,
                ..
            } if host_name == "WIN-TEST"
        ));

        let caps = client.recv_control().await.unwrap();
        assert_eq!(
            caps,
            ControlMessage::HostCapabilities {
                host_os: "windows".into(),
                audio_supported: true,
                p2p_endpoint_id: "p2p-win-01".into(),
                file_transfer_supported: true,
            }
        );

        // Input, SwitchSpace, PinchZoom, ClipboardPush dedup, AudioControl, WindowListRequest
        client
            .send_control(&ControlMessage::Input(InputEvent::TextCommit {
                text: "你好 Windows".into(),
                bracketed_paste_if_multiline: true,
            }))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::SwitchSpace { direction: 1 })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::PinchZoom {
                scale_delta: 0.25,
                x_norm: 0.5,
                y_norm: 0.5,
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::ClipboardPush {
                text: "sync-once".into(),
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::ClipboardPush {
                text: "sync-once".into(),
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::AudioControl { enabled: true })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::WindowListRequest)
            .await
            .unwrap();

        let win_resp = client.recv_control().await.unwrap();
        match win_resp {
            ControlMessage::WindowListResponse { windows } => {
                assert_eq!(windows.len(), 1);
                assert_eq!(windows[0].app_name, "Code");
            }
            other => panic!("unexpected response: {other:?}"),
        }

        // FileOffer rejection for oversized file
        client
            .send_control(&ControlMessage::FileOffer {
                transfer_id: 9,
                filename: "huge.iso".into(),
                size_bytes: MAX_INCOMING_FILE_BYTES + 1,
                sha256_hex: "0".repeat(64),
            })
            .await
            .unwrap();
        let file_resp = client.recv_control().await.unwrap();
        assert!(matches!(
            file_resp,
            ControlMessage::FileResponse {
                transfer_id: 9,
                accepted: false,
                ..
            }
        ));

        client
            .send_control(&ControlMessage::Ping { ts_us: 12345 })
            .await
            .unwrap();
        let pong = client.recv_control().await.unwrap();
        assert!(matches!(pong, ControlMessage::Pong { ts_us: 12345, .. }));

        assert!(platform.audio_on.load(Ordering::SeqCst));
        assert_eq!(platform.spaces.lock().unwrap().as_slice(), &[1]);
        assert_eq!(platform.zooms.lock().unwrap().as_slice(), &[0.25]);
        assert_eq!(
            platform.clip_texts.lock().unwrap().as_slice(),
            &["sync-once".to_string()]
        );

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
    }
}
