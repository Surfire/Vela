//! Async QUIC session controller over `vela_transport::VelaServer`.
//!
//! Handles `Hello` -> `HelloAck` + `HostCapabilities`, live WGC/MF video streaming,
//! WASAPI loopback audio streaming, 120Hz cursor separation (`0x06`), binary `FastInputPacket`
//! (`0x05`) + stylus input, `ClientCapabilities` / `RefreshRateControl` / `VideoQualityControl`,
//! `SwitchSpace`, `PinchZoom`, window management, SHA-256 loop-free bidirectional clipboard sync,
//! `FileOffer`/`FileResponse` streaming reception, and 120fps / 50Mbps ABR telemetry.

use crate::capture::{CaptureControl, EncodedVideoFrame, compute_encode_dimensions};
use crate::display::DisplayModeStatus;
use crate::updater::sha256_hex_bytes;
use anyhow::Result;
use base64::Engine as _;
use bytes::Bytes;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{info, warn};
use vela_protocol::{
    AudioFrameHeader, ControlMessage, CursorUpdateHeader, FastInputPacket, InputEvent, Orientation,
    PROTOCOL_VERSION, VideoCodec, WindowInfo,
};
use vela_transport::abr::ABR_HARD_MAX_KBPS;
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

/// Parameters negotiated from `Hello` / `ClientCapabilities` to launch a session capture worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoSessionRequest {
    pub width: u16,
    pub height: u16,
    pub fps: u8,
    pub bitrate_kbps: u32,
    pub codec: VideoCodec,
    pub hide_cursor: bool,
}

/// Owned handle to a running session video capture thread; stops automatically on drop.
pub struct StartedVideoSession {
    pub control: Arc<CaptureControl>,
    join_handle: Option<std::thread::JoinHandle<()>>,
}

impl StartedVideoSession {
    pub fn new(
        control: Arc<CaptureControl>,
        join_handle: Option<std::thread::JoinHandle<()>>,
    ) -> Self {
        Self {
            control,
            join_handle,
        }
    }

    pub fn stop_and_join(mut self) {
        self.control.stop();
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for StartedVideoSession {
    fn drop(&mut self) {
        self.control.stop();
    }
}

/// Platform backend interface injected into `SessionController` (real Win32 on Windows, mockable in tests).
pub trait HostPlatform: Send + Sync + 'static {
    fn host_name(&self) -> String;
    fn p2p_endpoint_id(&self) -> String;
    fn downloads_dir(&self) -> PathBuf;
    fn display_status(&self) -> DisplayModeStatus;
    fn clipboard_sync_enabled(&self) -> bool;
    fn inject_input(&self, event: &InputEvent);
    fn inject_fast_input(&self, pkt: &FastInputPacket);
    fn switch_space(&self, direction: i8);
    fn pinch_zoom(&self, scale_delta: f32, x_norm: f32, y_norm: f32);
    fn list_windows(&self) -> Vec<WindowInfo>;
    fn pull_window(&self, window_id: u32);
    fn return_window(&self, window_id: u32);
    fn return_all_windows(&self);
    fn focus_window(&self, window_id: u32);
    fn set_clipboard_text(&self, text: &str);
    fn set_clipboard_image(&self, mime: &str, bytes: &[u8]);
    fn subscribe_host_clipboard(&self) -> Option<broadcast::Receiver<String>> {
        None
    }
    fn start_video_session(
        &self,
        _req: VideoSessionRequest,
        _tx: mpsc::Sender<EncodedVideoFrame>,
    ) -> Option<StartedVideoSession> {
        None
    }
    fn start_audio_stream(&self, _tx: mpsc::Sender<(AudioFrameHeader, Bytes)>) {}
    fn stop_audio_stream(&self) {}
    fn start_cursor_tracker(&self, _tx: mpsc::Sender<(CursorUpdateHeader, Bytes)>) {}
    fn stop_cursor_tracker(&self) {}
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
    let remote_ip = session.remote_address().ip();
    let remote_addr = session.remote_label();
    let is_usb_loopback = remote_ip.is_loopback();
    let dedup = Arc::new(Mutex::new(ClipboardDedup::default()));
    let initial_bitrate_kbps = if is_usb_loopback {
        45_000u32
    } else {
        20_000u32
    };
    let mut abr = AbrController::with_caps(initial_bitrate_kbps, ABR_HARD_MAX_KBPS, 60);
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

    // Dedicated binary FastInput (`0x05`) receiver task (zero JSON / zero control lock contention).
    let fast_input_task = {
        let sess = Arc::clone(&session);
        let plat = Arc::clone(&platform);
        tokio::spawn(async move {
            while let Ok(pkt) = sess.recv_fast_input().await {
                plat.inject_fast_input(&pkt);
            }
        })
    };

    // Host -> Android clipboard push task (deduplicated via SHA-256 to prevent echo loops).
    let host_clip_task = platform.subscribe_host_clipboard().map(|mut rx| {
        let sess = Arc::clone(&session);
        let plat = Arc::clone(&platform);
        let dedup_ref = Arc::clone(&dedup);
        tokio::spawn(async move {
            while let Ok(text) = rx.recv().await {
                if !plat.clipboard_sync_enabled() || text.is_empty() {
                    continue;
                }
                let should_push = dedup_ref
                    .lock()
                    .map(|mut d| d.record_text(&text))
                    .unwrap_or(false);
                if should_push
                    && sess
                        .send_control(&ControlMessage::ClipboardPush { text })
                        .await
                        .is_err()
                {
                    break;
                }
            }
        })
    });

    let mut active_video: Option<StartedVideoSession> = None;
    let mut video_pump_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut audio_pump_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut cursor_pump_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut client_cursor_enabled = false;

    loop {
        let msg = match session.recv_control().await {
            Ok(m) => m,
            Err(_) => break,
        };

        match msg {
            ControlMessage::Hello {
                protocol_version: _,
                client_name,
                width,
                height,
                prefer_codec,
                ..
            } => {
                let disp = platform.display_status();
                let (enc_w, enc_h) =
                    compute_encode_dimensions(disp.width, disp.height, width, height);
                let orientation = if enc_w >= enc_h {
                    Orientation::Landscape
                } else {
                    Orientation::Portrait
                };
                status.client_name = client_name.clone();
                let _ = status_tx.send(status.clone());

                session
                    .send_control(&ControlMessage::HelloAck {
                        protocol_version: PROTOCOL_VERSION,
                        host_name: platform.host_name(),
                        display_width: enc_w,
                        display_height: enc_h,
                        scale: disp.scale,
                        orientation,
                        active_codec: prefer_codec,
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

                // Stop any prior capture worker before launching fresh session video pump.
                if let Some(task) = video_pump_task.take() {
                    task.abort();
                }
                if let Some(prev) = active_video.take() {
                    let _ = tokio::task::spawn_blocking(move || prev.stop_and_join()).await;
                }

                let (v_tx, mut v_rx) = mpsc::channel::<EncodedVideoFrame>(4);
                let req = VideoSessionRequest {
                    width: enc_w,
                    height: enc_h,
                    fps: abr.max_fps(),
                    bitrate_kbps: initial_bitrate_kbps,
                    codec: prefer_codec,
                    hide_cursor: client_cursor_enabled,
                };
                if let Some(started) = platform.start_video_session(req, v_tx) {
                    let sess_v = Arc::clone(&session);
                    let ctrl_v = Arc::clone(&started.control);
                    video_pump_task = Some(tokio::spawn(async move {
                        while let Some(frame) = v_rx.recv().await {
                            match sess_v.send_video_frame(frame.header, frame.payload).await {
                                Ok(true) => {
                                    // QUIC stalled on a reference frame: request immediate IDR.
                                    ctrl_v.request_keyframe();
                                }
                                Ok(false) => {}
                                Err(_) => break,
                            }
                        }
                    }));
                    active_video = Some(started);
                }

                info!(
                    "Vela Windows session handshake complete with '{}' ({}x{}, codec={:?}, usb={})",
                    client_name, enc_w, enc_h, prefer_codec, is_usb_loopback
                );
            }
            ControlMessage::ClientCapabilities {
                max_refresh_hz,
                supports_client_cursor,
                ..
            } => {
                let cap_fps = max_refresh_hz.clamp(30, 120) as u8;
                abr.set_caps(ABR_HARD_MAX_KBPS, cap_fps);
                client_cursor_enabled = supports_client_cursor;
                if let Some(video) = active_video.as_ref() {
                    video.control.set_target_fps(cap_fps);
                    video.control.set_hide_cursor(supports_client_cursor);
                }

                if supports_client_cursor {
                    if cursor_pump_task.is_none() {
                        let (c_tx, mut c_rx) = mpsc::channel::<(CursorUpdateHeader, Bytes)>(32);
                        platform.start_cursor_tracker(c_tx);
                        let sess_c = Arc::clone(&session);
                        cursor_pump_task = Some(tokio::spawn(async move {
                            while let Some((hdr, png)) = c_rx.recv().await {
                                if sess_c.send_cursor_update(hdr, png).await.is_err() {
                                    break;
                                }
                            }
                        }));
                    }
                } else {
                    platform.stop_cursor_tracker();
                    if let Some(task) = cursor_pump_task.take() {
                        task.abort();
                    }
                }
            }
            ControlMessage::RefreshRateControl { target_hz } => {
                let cap_fps = target_hz.clamp(30, 120) as u8;
                abr.set_caps(ABR_HARD_MAX_KBPS, cap_fps);
                if let Some(video) = active_video.as_ref() {
                    video.control.set_target_fps(cap_fps);
                }
            }
            ControlMessage::VideoQualityControl { color_mode } => {
                let target_max_kbps = match color_mode.trim() {
                    "444" | "10bit_420" => ABR_HARD_MAX_KBPS,
                    _ => ABR_HARD_MAX_KBPS,
                };
                abr.set_caps(target_max_kbps, abr.max_fps());
                if let Some(video) = active_video.as_ref() {
                    video.control.request_keyframe();
                }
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
                if enabled {
                    if let Some(task) = audio_pump_task.take() {
                        task.abort();
                    }
                    platform.stop_audio_stream();
                    let (a_tx, mut a_rx) = mpsc::channel::<(AudioFrameHeader, Bytes)>(32);
                    platform.start_audio_stream(a_tx);
                    let sess_a = Arc::clone(&session);
                    audio_pump_task = Some(tokio::spawn(async move {
                        while let Some((hdr, payload)) = a_rx.recv().await {
                            if sess_a.send_audio_frame(hdr, payload).await.is_err() {
                                break;
                            }
                        }
                    }));
                } else {
                    platform.stop_audio_stream();
                    if let Some(task) = audio_pump_task.take() {
                        task.abort();
                    }
                }
                status.audio_streaming = enabled;
                let _ = status_tx.send(status.clone());
            }
            ControlMessage::RequestKeyframe => {
                if let Some(video) = active_video.as_ref() {
                    video.control.request_keyframe();
                }
            }
            ControlMessage::SetOrientation { width, height, .. } => {
                let disp = platform.display_status();
                let (enc_w, enc_h) =
                    compute_encode_dimensions(disp.width, disp.height, width, height);
                let orientation = if enc_w >= enc_h {
                    Orientation::Landscape
                } else {
                    Orientation::Portrait
                };
                session
                    .send_control(&ControlMessage::DisplayChanged {
                        width: enc_w,
                        height: enc_h,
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
                if let Some(video) = active_video.as_ref() {
                    video
                        .control
                        .set_target_bitrate_kbps(action.target_bitrate_kbps);
                    video.control.set_target_fps(action.target_fps);
                }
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

    // Structured session teardown: stop every background worker before returning.
    fast_input_task.abort();
    if let Some(task) = host_clip_task {
        task.abort();
    }
    platform.stop_audio_stream();
    if let Some(task) = audio_pump_task {
        task.abort();
    }
    platform.stop_cursor_tracker();
    if let Some(task) = cursor_pump_task {
        task.abort();
    }
    if let Some(task) = video_pump_task {
        task.abort();
    }
    if let Some(video) = active_video {
        let _ = tokio::task::spawn_blocking(move || video.stop_and_join()).await;
    }

    tokio::time::sleep(Duration::from_millis(10)).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use vela_protocol::{AudioCodec, FastInputOp, VIDEO_FLAG_KEYFRAME, VideoFrameHeader};
    use vela_transport::{ReceivedMedia, connect_race};

    struct MockPlatform {
        inputs: Mutex<Vec<InputEvent>>,
        fast_inputs: Mutex<Vec<FastInputPacket>>,
        spaces: Mutex<Vec<i8>>,
        zooms: Mutex<Vec<f32>>,
        clip_texts: Mutex<Vec<String>>,
        clip_images: Mutex<Vec<(String, Vec<u8>)>>,
        audio_on: AtomicBool,
        cursor_on: AtomicBool,
        pulled: Mutex<Vec<u32>>,
        downloads: PathBuf,
        host_clip_tx: broadcast::Sender<String>,
        video_control: Mutex<Option<Arc<CaptureControl>>>,
    }

    impl MockPlatform {
        fn new() -> Self {
            let (host_clip_tx, _) = broadcast::channel(16);
            Self {
                inputs: Mutex::new(Vec::new()),
                fast_inputs: Mutex::new(Vec::new()),
                spaces: Mutex::new(Vec::new()),
                zooms: Mutex::new(Vec::new()),
                clip_texts: Mutex::new(Vec::new()),
                clip_images: Mutex::new(Vec::new()),
                audio_on: AtomicBool::new(false),
                cursor_on: AtomicBool::new(false),
                pulled: Mutex::new(Vec::new()),
                downloads: std::env::temp_dir().join("vela-win-mock-downloads"),
                host_clip_tx,
                video_control: Mutex::new(None),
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
        fn inject_fast_input(&self, pkt: &FastInputPacket) {
            self.fast_inputs.lock().unwrap().push(*pkt);
        }
        fn switch_space(&self, direction: i8) {
            self.spaces.lock().unwrap().push(direction);
        }
        fn pinch_zoom(&self, scale_delta: f32, _x_norm: f32, _y_norm: f32) {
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
        fn subscribe_host_clipboard(&self) -> Option<broadcast::Receiver<String>> {
            Some(self.host_clip_tx.subscribe())
        }
        fn start_video_session(
            &self,
            req: VideoSessionRequest,
            tx: mpsc::Sender<EncodedVideoFrame>,
        ) -> Option<StartedVideoSession> {
            let ctrl = CaptureControl::new(req.fps, req.bitrate_kbps, req.hide_cursor);
            *self.video_control.lock().unwrap() = Some(Arc::clone(&ctrl));
            let _ = tx.try_send(EncodedVideoFrame {
                header: VideoFrameHeader {
                    gop_id: 1,
                    frame_id: 1,
                    pts_us: 1_000,
                    width: req.width,
                    height: req.height,
                    codec: req.codec,
                    flags: VIDEO_FLAG_KEYFRAME,
                },
                payload: Bytes::from_static(b"\x00\x00\x00\x01\x65mock-idr"),
            });
            Some(StartedVideoSession::new(ctrl, None))
        }
        fn start_audio_stream(&self, tx: mpsc::Sender<(AudioFrameHeader, Bytes)>) {
            self.audio_on.store(true, Ordering::SeqCst);
            let _ = tx.try_send((
                AudioFrameHeader {
                    seq: 1,
                    pts_us: 20_000,
                    sample_rate: 48_000,
                    channels: 2,
                    codec: AudioCodec::Pcm16,
                },
                Bytes::from(vec![0u8; 64]),
            ));
        }
        fn stop_audio_stream(&self) {
            self.audio_on.store(false, Ordering::SeqCst);
        }
        fn start_cursor_tracker(&self, tx: mpsc::Sender<(CursorUpdateHeader, Bytes)>) {
            self.cursor_on.store(true, Ordering::SeqCst);
            let _ = tx.try_send((
                CursorUpdateHeader {
                    visible: true,
                    hot_x: 2,
                    hot_y: 2,
                    width: 16,
                    height: 16,
                    x_norm: 0.5,
                    y_norm: 0.5,
                    shape_hash: 0x1234,
                    img_len: 4,
                },
                Bytes::from_static(b"PNG!"),
            ));
        }
        fn stop_cursor_tracker(&self) {
            self.cursor_on.store(false, Ordering::SeqCst);
        }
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
    async fn full_quic_windows_session_streams_video_audio_cursor_fast_input_and_clipboard() {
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
                width: 2560,
                height: 1600,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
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

        // Video stream started immediately on Hello -> receive synthetic IDR frame
        let media = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("video timeout")
            .expect("video frame");
        assert!(matches!(
            media,
            ReceivedMedia::Video { header, .. } if header.is_keyframe() && header.width == 1920
        ));

        // ClientCapabilities -> enables 120Hz cap + hides video cursor + streams cursor update
        client
            .send_control(&ControlMessage::ClientCapabilities {
                max_refresh_hz: 120,
                form_factor: "tablet".into(),
                display_placement: "right".into(),
                supports_hevc_10bit: true,
                supports_hevc_444: false,
                supports_client_cursor: true,
                supports_stylus: true,
            })
            .await
            .unwrap();

        let (cur_hdr, cur_png) =
            tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
                .await
                .expect("cursor timeout")
                .expect("cursor update");
        assert!(cur_hdr.visible);
        assert_eq!(cur_hdr.shape_hash, 0x1234);
        assert_eq!(&cur_png[..], b"PNG!");

        // Binary FastInput (`0x05`) roundtrip
        let stylus_pkt = FastInputPacket {
            op: FastInputOp::Stylus as u8,
            flags: 0x01,
            aux: 0,
            f0: 0.5,
            f1: 0.5,
            f2: 0.8,
            f3: 0.1,
            f4: -0.2,
        };
        client.send_fast_input(stylus_pkt).await.unwrap();

        // AudioControl -> streams audio frame
        client
            .send_control(&ControlMessage::AudioControl { enabled: true })
            .await
            .unwrap();
        let audio = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("audio timeout")
            .expect("audio frame");
        assert!(matches!(
            audio,
            ReceivedMedia::Audio { header, .. } if header.sample_rate == 48_000
        ));

        // Host -> Android clipboard push
        let _ = platform.host_clip_tx.send("from-windows-host".into());
        let pushed_clip = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .expect("clip timeout")
            .expect("clip msg");
        assert_eq!(
            pushed_clip,
            ControlMessage::ClipboardPush {
                text: "from-windows-host".into()
            }
        );

        // RequestKeyframe bumps capture control generation
        let kf_before = platform
            .video_control
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .keyframe_generation();
        client
            .send_control(&ControlMessage::RequestKeyframe)
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 12345 })
            .await
            .unwrap();
        let pong = client.recv_control().await.unwrap();
        assert!(matches!(pong, ControlMessage::Pong { ts_us: 12345, .. }));
        let kf_after = platform
            .video_control
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .keyframe_generation();
        assert!(kf_after > kf_before);
        assert_eq!(platform.fast_inputs.lock().unwrap().len(), 1);

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        assert!(!platform.audio_on.load(Ordering::SeqCst));
        assert!(!platform.cursor_on.load(Ordering::SeqCst));
        assert!(
            platform
                .video_control
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .is_stopped()
        );
        server.close();
    }
}
