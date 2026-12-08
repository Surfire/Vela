//! Async QUIC session controller over `vela_transport::VelaServer`.
//!
//! Handles `Hello` -> `HelloAck` + `HostCapabilities` + initial `ScreenLockState`/`ActiveAppChanged`,
//! dynamic IddCx virtual display lifecycle (`VirtualDisplayManager`), live WGC/MF video streaming
//! (NV12 & 10-bit P010 HEVC + 250ms idle lossless PNG `StillFrame`), WASAPI loopback audio,
//! 120Hz cursor separation (`0x06`), binary `FastInputPacket` (`0x05`) + stylus input,
//! focus-borrow protection (`FocusArbitrator`), auto-IME editable focus probing (`EditableFocusProber`),
//! foreground terminal detection (`ActiveAppWatcher`), window drawer icons/thumbnails/auto-refresh,
//! Winlogon lock-screen monitoring + ~6 FPS GDI fallback streaming, SHA-256 loop-free bidirectional
//! clipboard sync, `FileOffer`/`FileResponse` streaming reception, and 120fps / 50Mbps ABR telemetry.

use crate::capture::{
    CaptureControl, EncodedStillFrame, EncodedVideoFrame, VideoColorMode, compute_encode_dimensions,
};
use crate::display::DisplayModeStatus;
use crate::display::vdd::{DisplayPlacement, VirtualDisplayResult, VirtualDisplaySpec};
use crate::input::{apply_clamped_delta_in_monitor, is_point_in_monitor};
use crate::lock_screen::{LockStateSnapshot, is_sas_key_chord};
use crate::updater::sha256_hex_bytes;
use crate::windows_mgr::interaction::{ActiveAppInfo, EditableFocusResult, FocusDecision};
use crate::windows_mgr::{select_auto_follow_window_ids, should_auto_follow_hwnd};
use anyhow::Result;
use base64::Engine as _;
use bytes::Bytes;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{info, warn};
use vela_protocol::{
    AppIconEntry, AudioFrameHeader, ControlMessage, CursorUpdateHeader, FastInputPacket,
    InputEvent, MouseButton, Orientation, PROTOCOL_VERSION, VideoCodec, WindowInfo,
    WindowThumbnailEntry,
};
use vela_transport::abr::ABR_HARD_MAX_KBPS;
use vela_transport::{AbrController, VelaServer, VelaSession};

/// Maximum incoming file transfer size accepted automatically (512 MiB).
pub const MAX_INCOMING_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum number of concurrent accepted-but-uncompleted incoming file offers per session.
pub const MAX_PENDING_FILE_OFFERS: usize = 64;
/// Maximum decoded clipboard image size (16 MiB).
pub const MAX_CLIPBOARD_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum pointer travel distance (pixels) between left button down & up to qualify as a non-drag click.
pub const MAX_CLICK_DRAG_DISTANCE_PX: i64 = 8;
/// Target frame cadence for the Winlogon GDI lock-screen still fallback (~6 FPS).
pub const LOCK_GDI_FALLBACK_INTERVAL: Duration = Duration::from_millis(166);
/// Cooldown (ms) after SAS / lock wake within which the Winlogon curtain is already dismissed.
pub const LOCK_WAKE_COOLDOWN_MS: u64 = 3_500;
/// Window (ms) after remote input during which newly opened physical-monitor windows auto-follow.
pub const AUTO_FOLLOW_REMOTE_WINDOW_MS: u64 = 4_000;
/// Debounce delay after a remote click/key/shortcut before checking for newly opened windows.
pub const AUTO_FOLLOW_INPUT_DELAY: Duration = Duration::from_millis(300);

const MAC_KEYCODE_RETURN: u16 = 36;
const MAC_KEYCODE_KP_ENTER: u16 = 76;

/// Shared handle allowing the desktop UI/tray to disconnect the active session cleanly.
#[derive(Clone, Default)]
pub struct SessionControlHandle {
    active: Arc<Mutex<Option<Arc<VelaSession>>>>,
}

impl SessionControlHandle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_active(&self, session: Option<Arc<VelaSession>>) {
        if let Ok(mut guard) = self.active.lock() {
            *guard = session;
        }
    }

    /// Closes the currently active client session, if any. Returns `true` if a session was closed.
    pub fn disconnect_active(&self) -> bool {
        let active = self.active.lock().ok().and_then(|mut g| g.take());
        if let Some(sess) = active {
            sess.close();
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingFileOffer {
    filename: String,
    size_bytes: u64,
    expected_sha256: String,
}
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

/// Parameters negotiated from `Hello` / `ClientCapabilities` / `SetOrientation` / `VideoQualityControl`
/// to launch or restart a session capture worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoSessionRequest {
    pub width: u16,
    pub height: u16,
    pub fps: u8,
    pub bitrate_kbps: u32,
    pub codec: VideoCodec,
    pub hide_cursor: bool,
    pub color_mode: VideoColorMode,
    pub target_device_name: Option<String>,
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
    fn inject_winlogon_unlock_text(&self, text: &str, wake_curtain_first: bool, press_enter: bool) {
        crate::input::dispatch_winlogon_unlock_text(text, wake_curtain_first, press_enter);
    }
    fn inject_fast_input(&self, pkt: &FastInputPacket);
    fn release_all_keys(&self) {}
    fn switch_space(&self, direction: i8);
    fn pinch_zoom(&self, scale_delta: f32, x_norm: f32, y_norm: f32);
    fn list_windows(&self) -> Vec<WindowInfo>;
    fn pull_window(&self, window_id: u32);
    fn should_auto_follow_window(&self, window_id: u32) -> bool {
        should_auto_follow_hwnd(window_id)
    }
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
        _video_tx: mpsc::Sender<EncodedVideoFrame>,
        _still_tx: Option<mpsc::Sender<EncodedStillFrame>>,
    ) -> Option<StartedVideoSession> {
        None
    }
    fn start_audio_stream(&self, _tx: mpsc::Sender<(AudioFrameHeader, Bytes)>) {}
    fn stop_audio_stream(&self) {}
    fn start_cursor_tracker(&self, _tx: mpsc::Sender<(CursorUpdateHeader, Bytes)>) {}
    fn stop_cursor_tracker(&self) {}

    // --- T2 Dynamic Virtual Display ---
    fn target_monitor_bounds(&self) -> (i32, i32, i32, i32) {
        let disp = self.display_status();
        (0, 0, i32::from(disp.width), i32::from(disp.height))
    }
    fn current_cursor_screen_pos(&self) -> Option<(i32, i32)> {
        None
    }
    fn ensure_virtual_display(&self, _spec: VirtualDisplaySpec) -> Option<VirtualDisplayResult> {
        None
    }
    fn set_display_placement(&self, _placement: DisplayPlacement) -> Option<VirtualDisplayResult> {
        None
    }
    fn active_display_device_name(&self) -> Option<String> {
        None
    }
    fn restore_virtual_display(&self) {}

    // --- T1-B Desktop Interaction Parity ---
    fn query_foreground_app(&self) -> Option<ActiveAppInfo> {
        None
    }
    fn start_active_app_watcher(&self, _tx: mpsc::Sender<ActiveAppInfo>) {}
    fn stop_active_app_watcher(&self) {}
    fn start_focus_prober(&self, _tx: mpsc::Sender<EditableFocusResult>) {}
    fn probe_editable_focus_after_click(
        &self,
        _screen_x: i32,
        _screen_y: i32,
        _monitor_bounds: (i32, i32, i32, i32),
    ) {
    }
    fn stop_focus_prober(&self) {}
    fn record_remote_input(&self) {}
    fn check_focus_click(&self, _force_borrow: bool) -> FocusDecision {
        FocusDecision::Allow
    }
    fn confirm_focus_borrow(&self) {}
    fn collect_missing_app_icons(
        &self,
        _windows: &[WindowInfo],
        _sent_bundle_ids: &mut HashSet<String>,
    ) -> Vec<AppIconEntry> {
        Vec::new()
    }
    fn capture_window_thumbnails(
        &self,
        _max_width: u16,
        _max_height: u16,
    ) -> Vec<WindowThumbnailEntry> {
        Vec::new()
    }

    // --- T3 Lock-Screen Monitor & Winlogon GDI Fallback ---
    fn probe_lock_state(&self) -> LockStateSnapshot {
        LockStateSnapshot::default()
    }
    fn start_lock_monitor(&self, _tx: mpsc::Sender<LockStateSnapshot>) {}
    fn stop_lock_monitor(&self) {}
    fn capture_lock_screen_frame(&self, _gop_id: u32, _frame_id: u32) -> Option<EncodedStillFrame> {
        None
    }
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

/// Splits a filename into `(stem, dot_ext)` suitable for collision-safe numbering (`name (1).ext`).
fn split_filename_stem_ext(name: &str) -> (&str, &str) {
    if let Some(dot) = name.rfind('.')
        && dot > 0
        && dot + 1 < name.len()
    {
        (&name[..dot], &name[dot..])
    } else {
        (name, "")
    }
}

/// Formats a collision-safe candidate filename (`report.pdf`, `report (1).pdf`, `README (2)`).
pub fn format_collision_safe_name(safe_name: &str, index: usize) -> String {
    if index == 0 {
        return safe_name.to_string();
    }
    let (stem, ext) = split_filename_stem_ext(safe_name);
    format!("{stem} ({index}){ext}")
}

/// Atomically moves `temp_path` into `dest_dir` under `safe_name` without ever overwriting an
/// existing file, falling back to `name (1).ext`, `name (2).ext`, etc.
pub fn commit_received_file_unique(
    temp_path: &Path,
    dest_dir: &Path,
    safe_name: &str,
) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dest_dir)?;
    for idx in 0..10_000usize {
        let candidate = dest_dir.join(format_collision_safe_name(safe_name, idx));
        match std::fs::hard_link(temp_path, &candidate) {
            Ok(()) => {
                let _ = std::fs::remove_file(temp_path);
                return Ok(candidate);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                // Filesystem without hard-link support (e.g. FAT32/exFAT): check & rename.
                if candidate.exists() {
                    continue;
                }
                std::fs::rename(temp_path, &candidate)?;
                return Ok(candidate);
            }
        }
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let (stem, ext) = split_filename_stem_ext(safe_name);
    let fallback = dest_dir.join(format!("{stem} ({ts}){ext}"));
    std::fs::rename(temp_path, &fallback)?;
    Ok(fallback)
}

/// Maps normalized `[0.0, 1.0]` pointer coordinates into desktop pixel coordinates inside `bounds`
/// `(left, top, width, height)`.
pub fn norm_to_screen_px(x_norm: f32, y_norm: f32, bounds: (i32, i32, i32, i32)) -> (i32, i32) {
    let (left, top, width, height) = bounds;
    let sx =
        left + ((f64::from(x_norm.clamp(0.0, 1.0)) * f64::from((width - 1).max(0))).round() as i32);
    let sy =
        top + ((f64::from(y_norm.clamp(0.0, 1.0)) * f64::from((height - 1).max(0))).round() as i32);
    (sx, sy)
}

/// Converts desktop pixel coordinates `(sx, sy)` into normalized `[0.0, 1.0]` coordinates inside `bounds`.
pub fn screen_px_to_norm(sx: i32, sy: i32, bounds: (i32, i32, i32, i32)) -> (f32, f32) {
    let (left, top, width, height) = bounds;
    let xn = if width > 1 {
        ((sx - left) as f32 / (width - 1) as f32).clamp(0.0, 1.0)
    } else {
        0.5
    };
    let yn = if height > 1 {
        ((sy - top) as f32 / (height - 1) as f32).clamp(0.0, 1.0)
    } else {
        0.5
    };
    (xn, yn)
}

/// Returns `true` when pointer movement between button down & up is `<= 8px` (non-drag click).
pub fn is_non_drag_click(down_px: (i32, i32), up_px: (i32, i32)) -> bool {
    let dx = i64::from(up_px.0) - i64::from(down_px.0);
    let dy = i64::from(up_px.1) - i64::from(down_px.1);
    dx * dx + dy * dy <= MAX_CLICK_DRAG_DISTANCE_PX * MAX_CLICK_DRAG_DISTANCE_PX
}

/// Returns `true` when the Winlogon wallpaper curtain should be woken before typing unlock text
/// (`last_wake_ms == 0` meaning never woken, or more than `LOCK_WAKE_COOLDOWN_MS` has elapsed).
pub fn should_wake_lock_curtain(last_wake_ms: u64, now_ms: u64) -> bool {
    last_wake_ms == 0 || now_ms.saturating_sub(last_wake_ms) > LOCK_WAKE_COOLDOWN_MS
}

/// Returns `true` when remote input occurred within `AUTO_FOLLOW_REMOTE_WINDOW_MS` (`< 4000ms`).
pub fn is_remote_input_recent(last_input_ms: u64, now_ms: u64) -> bool {
    last_input_ms != 0 && now_ms.saturating_sub(last_input_ms) < AUTO_FOLLOW_REMOTE_WINDOW_MS
}

fn elapsed_ms(start: Instant) -> u64 {
    start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
}

struct ResetAtomicBoolOnDrop(Arc<AtomicBool>);

impl Drop for ResetAtomicBoolOnDrop {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[derive(Clone, Copy, Debug)]
enum AutoFollowTrigger {
    Immediate,
    AfterInputDelay,
}

/// Converts a `LockStateSnapshot` into the wire `ControlMessage::ScreenLockState`.
pub fn lock_snapshot_to_control_message(snap: &LockStateSnapshot) -> ControlMessage {
    ControlMessage::ScreenLockState {
        locked: snap.locked,
        screen_sharing_available: snap.service_unlock_available,
        suggested_username: snap.suggested_username.clone(),
    }
}

fn mouse_button_bit(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1 << 0,
        MouseButton::Right => 1 << 1,
        MouseButton::Middle => 1 << 2,
    }
}

#[inline]
fn pack_video_ids(gop_id: u32, frame_id: u32) -> u64 {
    (u64::from(gop_id) << 32) | u64::from(frame_id)
}

#[inline]
fn unpack_video_ids(packed: u64) -> (u32, u32) {
    ((packed >> 32) as u32, (packed & 0xFFFF_FFFF) as u32)
}

/// Dedicated ~6 FPS OS-thread GDI fallback pump for `WinSta0\Winlogon` lock-screen streaming.
/// Runs on its own OS thread (never on Tokio's blocking pool) so `SetThreadDesktop` stays isolated.
struct LockGdiPump {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    pump_task: Option<tokio::task::JoinHandle<()>>,
}

impl LockGdiPump {
    fn start(
        session: Arc<VelaSession>,
        platform: Arc<dyn HostPlatform>,
        latest_video_ids: Arc<AtomicU64>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let (tx, mut rx) = mpsc::channel::<EncodedStillFrame>(2);

        let pump_task = tokio::spawn(async move {
            while let Some(still) = rx.recv().await {
                if session
                    .send_still_frame(still.header, still.payload)
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        let thread = std::thread::Builder::new()
            .name("vela-win-lock-gdi".to_string())
            .spawn(move || {
                let mut gdi_seq: u32 = 0;
                let sleep_slice = Duration::from_millis(20);
                while !stop_bg.load(Ordering::Relaxed) && !tx.is_closed() {
                    let tick_start = std::time::Instant::now();
                    gdi_seq = gdi_seq.wrapping_add(1).max(1);
                    let (last_gop, last_frame) =
                        unpack_video_ids(latest_video_ids.load(Ordering::Relaxed));
                    let gop_id = last_gop.max(1);
                    let frame_id = last_frame.saturating_add(gdi_seq);
                    if let Some(frame) = platform.capture_lock_screen_frame(gop_id, frame_id) {
                        let _ = tx.try_send(frame);
                    }

                    while tick_start.elapsed() < LOCK_GDI_FALLBACK_INTERVAL
                        && !stop_bg.load(Ordering::Relaxed)
                        && !tx.is_closed()
                    {
                        let remain = LOCK_GDI_FALLBACK_INTERVAL
                            .saturating_sub(tick_start.elapsed())
                            .min(sleep_slice);
                        std::thread::sleep(remain);
                    }
                }
            })
            .ok();

        Self {
            stop,
            thread,
            pump_task: Some(pump_task),
        }
    }

    async fn stop_async(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(task) = self.pump_task.take() {
            task.abort();
        }
        if let Some(handle) = self.thread.take() {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = handle.join();
            })
            .await;
        }
    }
}

impl Drop for LockGdiPump {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(task) = self.pump_task.take() {
            task.abort();
        }
    }
}

/// Resolves real encode dimensions, scale, orientation, and target display device name
/// from an optional `VirtualDisplayResult` with clean fallback to `DisplayModeStatus`.
fn resolve_display_geometry(
    vdd_result: Option<&VirtualDisplayResult>,
    fallback_disp: &DisplayModeStatus,
    fallback_device: Option<String>,
    req_w: u16,
    req_h: u16,
) -> (u16, u16, u8, Orientation, Option<String>) {
    let (mon_w, mon_h, scale, device_name) = match vdd_result {
        Some(VirtualDisplayResult::VirtualActive(active)) => (
            active.monitor.width,
            active.monitor.height,
            active.applied_spec.scale.clamp(1, 3),
            (!active.monitor.device_name.trim().is_empty())
                .then(|| active.monitor.device_name.clone())
                .or(fallback_device),
        ),
        Some(VirtualDisplayResult::PhysicalConfigured {
            monitor,
            applied_spec,
            ..
        }) => (
            monitor.width,
            monitor.height,
            applied_spec.scale.clamp(1, 3),
            (!monitor.device_name.trim().is_empty())
                .then(|| monitor.device_name.clone())
                .or(fallback_device),
        ),
        Some(VirtualDisplayResult::FallbackPhysical {
            monitor: Some(m), ..
        }) => (
            m.width,
            m.height,
            m.scale.clamp(1, 3),
            (!m.device_name.trim().is_empty())
                .then(|| m.device_name.clone())
                .or(fallback_device),
        ),
        _ => (
            fallback_disp.width,
            fallback_disp.height,
            fallback_disp.scale.clamp(1, 3),
            fallback_device,
        ),
    };

    let (enc_w, enc_h) = compute_encode_dimensions(mon_w, mon_h, req_w, req_h);
    let orientation = if enc_w >= enc_h {
        Orientation::Landscape
    } else {
        Orientation::Portrait
    };
    (enc_w, enc_h, scale, orientation, device_name)
}

async fn push_window_list_and_icons(
    session: &Arc<VelaSession>,
    platform: &Arc<dyn HostPlatform>,
    sent_icon_bundles: &Arc<Mutex<HashSet<String>>>,
    known_window_ids: Option<&Arc<Mutex<HashSet<u32>>>>,
    skip_if_empty: bool,
) -> Result<()> {
    let plat_list = Arc::clone(platform);
    let windows = tokio::task::spawn_blocking(move || plat_list.list_windows())
        .await
        .unwrap_or_default();
    if let Some(known_ref) = known_window_ids
        && let Ok(mut known) = known_ref.lock()
    {
        for w in &windows {
            known.insert(w.window_id);
        }
    }
    if skip_if_empty && windows.is_empty() {
        return Ok(());
    }
    session
        .send_control(&ControlMessage::WindowListResponse {
            windows: windows.clone(),
        })
        .await?;

    if !windows.is_empty() {
        let plat_icons = Arc::clone(platform);
        let sent_ref = Arc::clone(sent_icon_bundles);
        let icons = tokio::task::spawn_blocking(move || {
            let Ok(mut guard) = sent_ref.lock() else {
                return Vec::new();
            };
            plat_icons.collect_missing_app_icons(&windows, &mut guard)
        })
        .await
        .unwrap_or_default();
        if !icons.is_empty() {
            session
                .send_control(&ControlMessage::AppIconsResponse { icons })
                .await?;
        }
    }
    Ok(())
}

struct ActiveVideoHandles {
    started: Option<StartedVideoSession>,
    video_pump: Option<tokio::task::JoinHandle<()>>,
    still_pump: Option<tokio::task::JoinHandle<()>>,
    shared_ctrl: Arc<Mutex<Option<Arc<CaptureControl>>>>,
    latest_video_ids: Arc<AtomicU64>,
}

impl ActiveVideoHandles {
    fn new() -> Self {
        Self {
            started: None,
            video_pump: None,
            still_pump: None,
            shared_ctrl: Arc::new(Mutex::new(None)),
            latest_video_ids: Arc::new(AtomicU64::new(0)),
        }
    }

    async fn stop(&mut self) {
        if let Ok(mut guard) = self.shared_ctrl.lock() {
            *guard = None;
        }
        if let Some(task) = self.still_pump.take() {
            task.abort();
        }
        if let Some(task) = self.video_pump.take() {
            task.abort();
        }
        if let Some(prev) = self.started.take() {
            let _ = tokio::task::spawn_blocking(move || prev.stop_and_join()).await;
        }
    }

    async fn restart(
        &mut self,
        session: &Arc<VelaSession>,
        platform: &Arc<dyn HostPlatform>,
        req: VideoSessionRequest,
    ) {
        self.stop().await;

        let (v_tx, mut v_rx) = mpsc::channel::<EncodedVideoFrame>(4);
        let (s_tx, mut s_rx) = mpsc::channel::<EncodedStillFrame>(2);
        if let Some(started) = platform.start_video_session(req, v_tx, Some(s_tx)) {
            if let Ok(mut guard) = self.shared_ctrl.lock() {
                *guard = Some(Arc::clone(&started.control));
            }
            let sess_v = Arc::clone(session);
            let ctrl_v = Arc::clone(&started.control);
            let ids_v = Arc::clone(&self.latest_video_ids);
            self.video_pump = Some(tokio::spawn(async move {
                while let Some(frame) = v_rx.recv().await {
                    ids_v.store(
                        pack_video_ids(frame.header.gop_id, frame.header.frame_id),
                        Ordering::Relaxed,
                    );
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

            let sess_s = Arc::clone(session);
            self.still_pump = Some(tokio::spawn(async move {
                while let Some(still) = s_rx.recv().await {
                    if sess_s
                        .send_still_frame(still.header, still.payload)
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }));

            self.started = Some(started);
        }
    }

    fn control(&self) -> Option<&Arc<CaptureControl>> {
        self.started.as_ref().map(|v| &v.control)
    }
}

/// Runs the QUIC accept loop for `server`, serving one active Android client session at a time.
pub async fn run_server_loop(
    server: Arc<VelaServer>,
    platform: Arc<dyn HostPlatform>,
    status_tx: watch::Sender<SessionStatusSnapshot>,
) {
    run_server_loop_with_control(server, platform, status_tx, SessionControlHandle::new()).await;
}

/// Runs the QUIC accept loop for `server` with a shared `SessionControlHandle` so desktop UI /
/// tray actions can cleanly disconnect an active session.
pub async fn run_server_loop_with_control(
    server: Arc<VelaServer>,
    platform: Arc<dyn HostPlatform>,
    status_tx: watch::Sender<SessionStatusSnapshot>,
    control: SessionControlHandle,
) {
    while let Some(session) = server.accept().await {
        let session = Arc::new(session);
        control.set_active(Some(Arc::clone(&session)));
        let platform_clone = Arc::clone(&platform);
        let status_clone = status_tx.clone();
        if let Err(err) = handle_session(session, platform_clone, status_clone).await {
            warn!("Vela session ended: {err}");
        }
        control.set_active(None);
        let _ = status_tx.send(SessionStatusSnapshot::default());
    }
}

/// Drives one connected `VelaSession` until disconnect or transport close.
/// Guarantees structured teardown (stopping all pumps/monitors, returning pulled windows, and
/// restoring any virtual display changes) even when control I/O returns an error mid-session.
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
    let pending_offers = Arc::new(Mutex::new(HashMap::<u64, PendingFileOffer>::new()));
    let sent_icon_bundles = Arc::new(Mutex::new(HashSet::<String>::new()));
    let session_start = Instant::now();
    let is_locked_flag = Arc::new(AtomicBool::new(false));
    let last_lock_wake_ms = Arc::new(AtomicU64::new(0));
    let unlock_typing_active = Arc::new(AtomicBool::new(false));
    let last_remote_input_ms = Arc::new(AtomicU64::new(0));
    let known_window_ids = Arc::new(Mutex::new(HashSet::<u32>::new()));
    let has_vdd_flag = Arc::new(AtomicBool::new(false));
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
        let last_remote = Arc::clone(&last_remote_input_ms);
        tokio::spawn(async move {
            while let Ok(pkt) = sess.recv_fast_input().await {
                last_remote.store(elapsed_ms(session_start).max(1), Ordering::Relaxed);
                plat.record_remote_input();
                plat.inject_fast_input(&pkt);
            }
        })
    };

    // Single serialized incoming file-stream acceptor (correlates `transfer_id` against accepted
    // `pending_offers`, enforces exact byte count & SHA-256, and commits collision-safe filenames).
    let file_accept_task = {
        let sess = Arc::clone(&session);
        let plat = Arc::clone(&platform);
        let offers = Arc::clone(&pending_offers);
        tokio::spawn(async move {
            loop {
                let dest_dir = plat.downloads_dir();
                match sess.accept_file_stream(&dest_dir).await {
                    Ok((rx_id, temp_path, received, actual_sha)) => {
                        let offer = offers.lock().ok().and_then(|mut map| map.remove(&rx_id));
                        let Some(offer) = offer else {
                            let _ = std::fs::remove_file(&temp_path);
                            let _ = sess
                                .send_control(&ControlMessage::FileProgress {
                                    transfer_id: rx_id,
                                    bytes_done: received,
                                    total_bytes: received,
                                    done: false,
                                    error: "unrecognized or unaccepted file transfer_id".into(),
                                })
                                .await;
                            continue;
                        };

                        let final_err = if received > MAX_INCOMING_FILE_BYTES {
                            let _ = std::fs::remove_file(&temp_path);
                            "received file exceeds 512 MiB safety limit".to_string()
                        } else if received != offer.size_bytes {
                            let _ = std::fs::remove_file(&temp_path);
                            format!(
                                "file size mismatch: expected {} bytes, received {received}",
                                offer.size_bytes
                            )
                        } else if !offer.expected_sha256.is_empty()
                            && !actual_sha.eq_ignore_ascii_case(&offer.expected_sha256)
                        {
                            let _ = std::fs::remove_file(&temp_path);
                            format!(
                                "SHA-256 mismatch: expected {}, got {actual_sha}",
                                offer.expected_sha256
                            )
                        } else {
                            let dest_dir_commit = dest_dir.clone();
                            let filename_commit = offer.filename.clone();
                            let temp_commit = temp_path.clone();
                            match tokio::task::spawn_blocking(move || {
                                commit_received_file_unique(
                                    &temp_commit,
                                    &dest_dir_commit,
                                    &filename_commit,
                                )
                            })
                            .await
                            {
                                Ok(Ok(_saved_path)) => String::new(),
                                Ok(Err(e)) => {
                                    let _ = std::fs::remove_file(&temp_path);
                                    format!("failed to save file: {e}")
                                }
                                Err(e) => {
                                    let _ = std::fs::remove_file(&temp_path);
                                    format!("file save task failed: {e}")
                                }
                            }
                        };

                        let _ = sess
                            .send_control(&ControlMessage::FileProgress {
                                transfer_id: rx_id,
                                bytes_done: received,
                                total_bytes: offer.size_bytes,
                                done: final_err.is_empty(),
                                error: final_err,
                            })
                            .await;
                    }
                    Err(_) => break,
                }
            }
        })
    };

    // Serialized auto-follow watcher pulling newly opened physical-monitor windows onto the active
    // virtual display when remote input was recent (<4s) and physical HID is idle (>=1.5s).
    let (auto_follow_tx, mut auto_follow_rx) = mpsc::channel::<AutoFollowTrigger>(16);
    let auto_follow_task = {
        let sess_af = Arc::clone(&session);
        let plat_af = Arc::clone(&platform);
        let sent_icons_af = Arc::clone(&sent_icon_bundles);
        let known_af = Arc::clone(&known_window_ids);
        let last_remote_af = Arc::clone(&last_remote_input_ms);
        let locked_af = Arc::clone(&is_locked_flag);
        let vdd_af = Arc::clone(&has_vdd_flag);
        tokio::spawn(async move {
            while let Some(trigger) = auto_follow_rx.recv().await {
                if matches!(trigger, AutoFollowTrigger::AfterInputDelay) {
                    let sleep = tokio::time::sleep(AUTO_FOLLOW_INPUT_DELAY);
                    tokio::pin!(sleep);
                    loop {
                        tokio::select! {
                            _ = &mut sleep => break,
                            next = auto_follow_rx.recv() => match next {
                                Some(AutoFollowTrigger::Immediate) => break,
                                Some(AutoFollowTrigger::AfterInputDelay) => {}
                                None => return,
                            }
                        }
                    }
                }
                while auto_follow_rx.try_recv().is_ok() {}

                if locked_af.load(Ordering::Relaxed) {
                    continue;
                }
                let has_vdd = vdd_af.load(Ordering::Relaxed);
                if !has_vdd {
                    continue;
                }
                let now_ms = elapsed_ms(session_start);
                let remote_active =
                    is_remote_input_recent(last_remote_af.load(Ordering::Relaxed), now_ms);
                let local_hid_idle = plat_af.check_focus_click(false) == FocusDecision::Allow;

                let plat_scan = Arc::clone(&plat_af);
                let known_scan = Arc::clone(&known_af);
                let pulled_any = tokio::task::spawn_blocking(move || {
                    let windows = plat_scan.list_windows();
                    let candidates = {
                        let Ok(mut known) = known_scan.lock() else {
                            return false;
                        };
                        let ids = select_auto_follow_window_ids(
                            &windows,
                            &known,
                            remote_active,
                            local_hid_idle,
                            has_vdd,
                        );
                        for w in &windows {
                            known.insert(w.window_id);
                        }
                        ids
                    };
                    let mut pulled = false;
                    for wid in candidates {
                        if plat_scan.should_auto_follow_window(wid) {
                            plat_scan.pull_window(wid);
                            pulled = true;
                        }
                    }
                    pulled
                })
                .await
                .unwrap_or(false);

                if pulled_any
                    && push_window_list_and_icons(
                        &sess_af,
                        &plat_af,
                        &sent_icons_af,
                        Some(&known_af),
                        false,
                    )
                    .await
                    .is_err()
                {
                    break;
                }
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

    // Editable focus prober (auto-summon Android keyboard on non-drag left click).
    let focus_pump_task = {
        let (f_tx, mut f_rx) = mpsc::channel::<EditableFocusResult>(16);
        platform.start_focus_prober(f_tx);
        let sess_f = Arc::clone(&session);
        tokio::spawn(async move {
            while let Some(res) = f_rx.recv().await {
                if sess_f
                    .send_control(&res.to_control_message())
                    .await
                    .is_err()
                {
                    break;
                }
            }
        })
    };

    let mut video_handles = ActiveVideoHandles::new();
    let mut audio_pump_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut cursor_pump_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut active_app_pump_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut lock_pump_task: Option<tokio::task::JoinHandle<()>> = None;

    let mut client_cursor_enabled = false;
    let mut has_completed_hello = false;
    let mut current_placement = DisplayPlacement::Corner;
    let mut current_color_mode = VideoColorMode::Auto;
    let mut current_codec = VideoCodec::Hevc;
    let mut current_req_width: u16 = 0;
    let mut current_req_height: u16 = 0;
    let mut current_req_scale: u8 = 1;
    let mut current_req_orientation = Orientation::Landscape;
    let mut current_enc_width: u16 = 1920;
    let mut current_enc_height: u16 = 1080;
    let mut current_target_hz: u16 = 60;
    let mut active_device_name: Option<String> = None;
    let mut left_down_px: Option<(i32, i32)> = None;
    let mut suppressed_button_mask: u8 = 0;

    let session_result: Result<()> = async {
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
                    scale,
                    orientation,
                    prefer_codec,
                } => {
                    current_req_width = width;
                    current_req_height = height;
                    current_req_scale = scale.clamp(1, 3);
                    current_req_orientation = orientation;
                    current_codec = prefer_codec;

                    let spec = VirtualDisplaySpec {
                        width,
                        height,
                        refresh_hz: current_target_hz,
                        scale: current_req_scale,
                        orientation,
                        placement: current_placement,
                    };
                    let plat_vdd = Arc::clone(&platform);
                    let vdd_res = tokio::task::spawn_blocking(move || {
                        plat_vdd.ensure_virtual_display(spec)
                    })
                    .await
                    .ok()
                    .flatten();

                    let disp = platform.display_status();
                    let fallback_dev = platform.active_display_device_name();
                    let (enc_w, enc_h, resolved_scale, resolved_orientation, resolved_dev) =
                        resolve_display_geometry(
                            vdd_res.as_ref(),
                            &disp,
                            fallback_dev,
                            width,
                            height,
                        );
                    current_enc_width = enc_w;
                    current_enc_height = enc_h;
                    active_device_name = resolved_dev;
                    has_vdd_flag.store(
                        active_device_name.is_some()
                            && (vdd_res.as_ref().is_some_and(|r| r.is_virtual())
                                || disp.has_virtual_display),
                        Ordering::Relaxed,
                    );

                    status.client_name = client_name.clone();
                    let _ = status_tx.send(status.clone());

                    session
                        .send_control(&ControlMessage::HelloAck {
                            protocol_version: PROTOCOL_VERSION,
                            host_name: platform.host_name(),
                            display_width: enc_w,
                            display_height: enc_h,
                            scale: resolved_scale,
                            orientation: resolved_orientation,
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

                    // Emit initial ScreenLockState right after HostCapabilities (so Android already
                    // knows host_os == "windows" before evaluating WindowsLockUnlockPolicy) and
                    // launch the background LockStateMonitor + Winlogon GDI fallback pump.
                    let initial_lock = platform.probe_lock_state();
                    is_locked_flag.store(initial_lock.locked, Ordering::Relaxed);
                    session
                        .send_control(&lock_snapshot_to_control_message(&initial_lock))
                        .await?;

                    // Immediately warp cursor to the center of the active display when unlocked so
                    // CursorTrackerController sees the cursor inside monitor_bounds on millisecond 0.
                    if !initial_lock.locked {
                        platform.inject_input(&InputEvent::PointerMove {
                            x_norm: 0.5,
                            y_norm: 0.5,
                        });
                    }

                    // Seed known_window_ids before starting ActiveAppWatcher so pre-existing
                    // physical-monitor windows are never auto-pulled.
                    {
                        let plat_seed = Arc::clone(&platform);
                        let known_seed = Arc::clone(&known_window_ids);
                        let _ = tokio::task::spawn_blocking(move || {
                            let windows = plat_seed.list_windows();
                            if let Ok(mut known) = known_seed.lock() {
                                for w in windows {
                                    known.insert(w.window_id);
                                }
                            }
                        })
                        .await;
                    }

                    if lock_pump_task.is_none() {
                        let (l_tx, mut l_rx) = mpsc::channel::<LockStateSnapshot>(16);
                        platform.start_lock_monitor(l_tx);
                        let sess_l = Arc::clone(&session);
                        let plat_l = Arc::clone(&platform);
                        let ctrl_l = Arc::clone(&video_handles.shared_ctrl);
                        let ids_l = Arc::clone(&video_handles.latest_video_ids);
                        let locked_l = Arc::clone(&is_locked_flag);
                        let seed_lock = initial_lock;
                        lock_pump_task = Some(tokio::spawn(async move {
                            let mut last_lock = seed_lock;
                            let mut gdi_pump: Option<LockGdiPump> =
                                if last_lock.locked && last_lock.service_unlock_available {
                                    Some(LockGdiPump::start(
                                        Arc::clone(&sess_l),
                                        Arc::clone(&plat_l),
                                        Arc::clone(&ids_l),
                                    ))
                                } else {
                                    None
                                };

                            while let Some(snap) = l_rx.recv().await {
                                locked_l.store(snap.locked, Ordering::Relaxed);
                                if snap == last_lock {
                                    continue;
                                }
                                let was_locked = last_lock.locked;
                                last_lock = snap.clone();
                                if sess_l
                                    .send_control(&lock_snapshot_to_control_message(&snap))
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                                if snap.locked && snap.service_unlock_available {
                                    if gdi_pump.is_none() {
                                        gdi_pump = Some(LockGdiPump::start(
                                            Arc::clone(&sess_l),
                                            Arc::clone(&plat_l),
                                            Arc::clone(&ids_l),
                                        ));
                                    }
                                } else {
                                    if let Some(pump) = gdi_pump.take() {
                                        pump.stop_async().await;
                                    }
                                    if !snap.locked && was_locked {
                                        // Warp cursor off Primary Monitor 1 onto active virtual display
                                        // immediately after unlock so trackpad + cursor overlay work at 0ms.
                                        plat_l.inject_input(&InputEvent::PointerMove {
                                            x_norm: 0.5,
                                            y_norm: 0.5,
                                        });
                                        if let Ok(guard) = ctrl_l.lock()
                                            && let Some(ctrl) = guard.as_ref()
                                        {
                                            ctrl.request_keyframe();
                                        }
                                    }
                                }
                            }

                            if let Some(pump) = gdi_pump.take() {
                                pump.stop_async().await;
                            }
                        }));
                    }

                    // Emit initial foreground app (if known) and start deduplicated ActiveAppWatcher.
                    let initial_app = platform.query_foreground_app();
                    if let Some(ref app) = initial_app {
                        session.send_control(&app.to_control_message()).await?;
                    }
                    if active_app_pump_task.is_none() {
                        let (app_tx, mut app_rx) = mpsc::channel::<ActiveAppInfo>(16);
                        platform.start_active_app_watcher(app_tx);
                        let sess_app = Arc::clone(&session);
                        let af_tx_app = auto_follow_tx.clone();
                        let mut last_app = initial_app;
                        active_app_pump_task = Some(tokio::spawn(async move {
                            while let Some(info) = app_rx.recv().await {
                                if last_app.as_ref() == Some(&info) {
                                    continue;
                                }
                                last_app = Some(info.clone());
                                if sess_app
                                    .send_control(&info.to_control_message())
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                                let _ = af_tx_app.try_send(AutoFollowTrigger::Immediate);
                            }
                        }));
                    }

                    let req = VideoSessionRequest {
                        width: enc_w,
                        height: enc_h,
                        fps: abr.max_fps(),
                        bitrate_kbps: initial_bitrate_kbps,
                        codec: prefer_codec,
                        hide_cursor: client_cursor_enabled,
                        color_mode: current_color_mode,
                        target_device_name: active_device_name.clone(),
                    };
                    video_handles.restart(&session, &platform, req).await;
                    has_completed_hello = true;

                    info!(
                        "Vela Windows session handshake complete with '{}' ({}x{}, codec={:?}, device={:?}, usb={})",
                        client_name,
                        enc_w,
                        enc_h,
                        prefer_codec,
                        active_device_name,
                        is_usb_loopback
                    );
                }
                ControlMessage::ClientCapabilities {
                    max_refresh_hz,
                    display_placement,
                    supports_client_cursor,
                    ..
                } => {
                    let cap_fps = max_refresh_hz.clamp(30, 120) as u8;
                    current_target_hz = u16::from(cap_fps);
                    abr.set_caps(ABR_HARD_MAX_KBPS, cap_fps);
                    client_cursor_enabled = supports_client_cursor;
                    if let Some(ctrl) = video_handles.control() {
                        ctrl.set_target_fps(cap_fps);
                        ctrl.set_hide_cursor(supports_client_cursor);
                    }

                    if !display_placement.trim().is_empty() {
                        let parsed = DisplayPlacement::from_wire(&display_placement);
                        if parsed != current_placement {
                            current_placement = parsed;
                            let plat_pl = Arc::clone(&platform);
                            if let Ok(Some(res)) = tokio::task::spawn_blocking(move || {
                                plat_pl.set_display_placement(parsed)
                            })
                            .await
                                && let Some(dev) = res.device_name()
                                && !dev.trim().is_empty()
                            {
                                active_device_name = Some(dev.to_string());
                            }
                        }
                    }

                    if supports_client_cursor {
                        if cursor_pump_task.is_none() {
                            let (c_tx, mut c_rx) =
                                mpsc::channel::<(CursorUpdateHeader, Bytes)>(32);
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
                ControlMessage::DisplayPlacementControl { placement } => {
                    let parsed = DisplayPlacement::from_wire(&placement);
                    current_placement = parsed;
                    let plat_pl = Arc::clone(&platform);
                    if let Ok(Some(res)) = tokio::task::spawn_blocking(move || {
                        plat_pl.set_display_placement(parsed)
                    })
                    .await
                        && let Some(dev) = res.device_name()
                        && !dev.trim().is_empty()
                    {
                        active_device_name = Some(dev.to_string());
                    }
                }
                ControlMessage::RefreshRateControl { target_hz } => {
                    let cap_fps = target_hz.clamp(30, 120) as u8;
                    current_target_hz = u16::from(cap_fps);
                    abr.set_caps(ABR_HARD_MAX_KBPS, cap_fps);

                    if has_completed_hello
                        && (active_device_name.is_some()
                            || platform.active_display_device_name().is_some())
                    {
                        // Stop active capture FIRST so DXGI Desktop Duplication releases the output
                        // before ChangeDisplaySettingsExW runs (prevents 2-5s DWM mode-set stall).
                        video_handles.stop().await;

                        let spec = VirtualDisplaySpec {
                            width: current_req_width,
                            height: current_req_height,
                            refresh_hz: current_target_hz,
                            scale: current_req_scale,
                            orientation: current_req_orientation,
                            placement: current_placement,
                        };
                        let plat_vdd = Arc::clone(&platform);
                        let vdd_res = tokio::task::spawn_blocking(move || {
                            plat_vdd.ensure_virtual_display(spec)
                        })
                        .await
                        .ok()
                        .flatten();

                        if let Some(res) = vdd_res.as_ref() {
                            let disp = platform.display_status();
                            let fallback_dev = platform.active_display_device_name();
                            let (enc_w, enc_h, resolved_scale, resolved_orientation, resolved_dev) =
                                resolve_display_geometry(
                                    Some(res),
                                    &disp,
                                    fallback_dev,
                                    current_req_width,
                                    current_req_height,
                                );
                            active_device_name = resolved_dev;
                            has_vdd_flag.store(
                                active_device_name.is_some()
                                    && (res.is_virtual() || disp.has_virtual_display),
                                Ordering::Relaxed,
                            );
                            if enc_w != current_enc_width || enc_h != current_enc_height {
                                current_enc_width = enc_w;
                                current_enc_height = enc_h;
                                session
                                    .send_control(&ControlMessage::DisplayChanged {
                                        width: enc_w,
                                        height: enc_h,
                                        scale: resolved_scale,
                                        orientation: resolved_orientation,
                                    })
                                    .await?;
                            }
                        }

                        let req = VideoSessionRequest {
                            width: current_enc_width,
                            height: current_enc_height,
                            fps: cap_fps,
                            bitrate_kbps: status.bitrate_kbps,
                            codec: current_codec,
                            hide_cursor: client_cursor_enabled,
                            color_mode: current_color_mode,
                            target_device_name: active_device_name.clone(),
                        };
                        video_handles.restart(&session, &platform, req).await;
                    }

                    if let Some(ctrl) = video_handles.control() {
                        ctrl.set_target_fps(cap_fps);
                    }
                }
                ControlMessage::VideoQualityControl { color_mode } => {
                    let parsed = VideoColorMode::from_wire(&color_mode);
                    abr.set_caps(ABR_HARD_MAX_KBPS, abr.max_fps());
                    if parsed != current_color_mode {
                        current_color_mode = parsed;
                        if has_completed_hello {
                            let req = VideoSessionRequest {
                                width: current_enc_width,
                                height: current_enc_height,
                                fps: abr.max_fps(),
                                bitrate_kbps: status.bitrate_kbps,
                                codec: current_codec,
                                hide_cursor: client_cursor_enabled,
                                color_mode: current_color_mode,
                                target_device_name: active_device_name.clone(),
                            };
                            video_handles.restart(&session, &platform, req).await;
                        }
                    } else if let Some(ctrl) = video_handles.control() {
                        ctrl.request_keyframe();
                    }
                }
                ControlMessage::Input(event) => match event {
                    InputEvent::PointerButton {
                        x_norm,
                        y_norm,
                        button,
                        down: true,
                        use_current_pos,
                    } => {
                        let bounds = platform.target_monitor_bounds();
                        if platform.check_focus_click(false) == FocusDecision::RequireBorrow {
                            suppressed_button_mask |= mouse_button_bit(button);
                            if button == MouseButton::Left {
                                left_down_px = None;
                            }
                            let (notice_x, notice_y) = if use_current_pos {
                                platform
                                    .current_cursor_screen_pos()
                                    .map(|(sx, sy)| screen_px_to_norm(sx, sy, bounds))
                                    .unwrap_or((x_norm, y_norm))
                            } else {
                                (x_norm, y_norm)
                            };
                            session
                                .send_control(&ControlMessage::FocusRequiredNotice {
                                    reason: "Windows 物理键鼠活跃中，点此临时借用焦点".into(),
                                    x_norm: notice_x,
                                    y_norm: notice_y,
                                })
                                .await?;
                        } else {
                            suppressed_button_mask &= !mouse_button_bit(button);
                            if button == MouseButton::Left {
                                let down_px = if use_current_pos {
                                    match platform.current_cursor_screen_pos() {
                                        Some(pos) if is_point_in_monitor(pos, bounds) => pos,
                                        Some(_) => {
                                            apply_clamped_delta_in_monitor(None, 0.0, 0.0, bounds)
                                        }
                                        None => norm_to_screen_px(x_norm, y_norm, bounds),
                                    }
                                } else {
                                    norm_to_screen_px(x_norm, y_norm, bounds)
                                };
                                left_down_px = Some(down_px);
                            }
                            last_remote_input_ms
                                .store(elapsed_ms(session_start).max(1), Ordering::Relaxed);
                            platform.record_remote_input();
                            platform.inject_input(&InputEvent::PointerButton {
                                x_norm,
                                y_norm,
                                button,
                                down: true,
                                use_current_pos,
                            });
                        }
                    }
                    InputEvent::PointerButton {
                        x_norm,
                        y_norm,
                        button,
                        down: false,
                        use_current_pos,
                    } => {
                        let bit = mouse_button_bit(button);
                        if (suppressed_button_mask & bit) != 0 {
                            suppressed_button_mask &= !bit;
                            if button == MouseButton::Left {
                                left_down_px = None;
                            }
                        } else {
                            last_remote_input_ms
                                .store(elapsed_ms(session_start).max(1), Ordering::Relaxed);
                            platform.record_remote_input();
                            platform.inject_input(&InputEvent::PointerButton {
                                x_norm,
                                y_norm,
                                button,
                                down: false,
                                use_current_pos,
                            });
                            if button == MouseButton::Left
                                && let Some(down_px) = left_down_px.take()
                            {
                                let bounds = platform.target_monitor_bounds();
                                let up_px = if use_current_pos {
                                    match platform.current_cursor_screen_pos() {
                                        Some(pos) if is_point_in_monitor(pos, bounds) => pos,
                                        Some(_) => {
                                            apply_clamped_delta_in_monitor(None, 0.0, 0.0, bounds)
                                        }
                                        None => norm_to_screen_px(x_norm, y_norm, bounds),
                                    }
                                } else {
                                    norm_to_screen_px(x_norm, y_norm, bounds)
                                };
                                if is_non_drag_click(down_px, up_px) {
                                    platform.probe_editable_focus_after_click(
                                        up_px.0, up_px.1, bounds,
                                    );
                                }
                            }
                            if !is_locked_flag.load(Ordering::Relaxed) {
                                let _ = auto_follow_tx.try_send(AutoFollowTrigger::AfterInputDelay);
                            }
                        }
                    }
                    InputEvent::ConfirmFocusBorrow {
                        x_norm,
                        y_norm,
                        button,
                    } => {
                        suppressed_button_mask &= !mouse_button_bit(button);
                        left_down_px = None;
                        last_remote_input_ms
                            .store(elapsed_ms(session_start).max(1), Ordering::Relaxed);
                        platform.confirm_focus_borrow();
                        platform.record_remote_input();
                        platform.inject_input(&InputEvent::ConfirmFocusBorrow {
                            x_norm,
                            y_norm,
                            button,
                        });
                        if button == MouseButton::Left {
                            let bounds = platform.target_monitor_bounds();
                            let (sx, sy) = norm_to_screen_px(x_norm, y_norm, bounds);
                            platform.probe_editable_focus_after_click(sx, sy, bounds);
                        }
                        if !is_locked_flag.load(Ordering::Relaxed) {
                            let _ = auto_follow_tx.try_send(AutoFollowTrigger::AfterInputDelay);
                        }
                    }
                    InputEvent::SemanticTap { x_norm, y_norm } => {
                        if platform.check_focus_click(false) == FocusDecision::RequireBorrow {
                            session
                                .send_control(&ControlMessage::FocusRequiredNotice {
                                    reason: "Windows 物理键鼠活跃中，点此临时借用焦点".into(),
                                    x_norm,
                                    y_norm,
                                })
                                .await?;
                        } else {
                            last_remote_input_ms
                                .store(elapsed_ms(session_start).max(1), Ordering::Relaxed);
                            platform.record_remote_input();
                            platform.inject_input(&InputEvent::SemanticTap { x_norm, y_norm });
                            let bounds = platform.target_monitor_bounds();
                            let (sx, sy) = norm_to_screen_px(x_norm, y_norm, bounds);
                            platform.probe_editable_focus_after_click(sx, sy, bounds);
                            if !is_locked_flag.load(Ordering::Relaxed) {
                                let _ = auto_follow_tx.try_send(AutoFollowTrigger::AfterInputDelay);
                            }
                        }
                    }
                    InputEvent::Key {
                        mac_keycode,
                        modifiers,
                        down,
                    } => {
                        // Suppress Android's trailing Return key while hardware Winlogon unlock
                        // typing is actively submitting credentials so Enter is never double-sent.
                        if unlock_typing_active.load(Ordering::Relaxed)
                            && modifiers == 0
                            && matches!(mac_keycode, MAC_KEYCODE_RETURN | MAC_KEYCODE_KP_ENTER)
                        {
                            continue;
                        }
                        let now_ms = elapsed_ms(session_start).max(1);
                        let sas = is_sas_key_chord(mac_keycode, modifiers);
                        if sas && down {
                            last_lock_wake_ms.store(now_ms, Ordering::Relaxed);
                        }
                        last_remote_input_ms.store(now_ms, Ordering::Relaxed);
                        platform.record_remote_input();
                        platform.inject_input(&InputEvent::Key {
                            mac_keycode,
                            modifiers,
                            down,
                        });
                        if down && !sas && !is_locked_flag.load(Ordering::Relaxed) {
                            let _ = auto_follow_tx.try_send(AutoFollowTrigger::AfterInputDelay);
                        }
                    }
                    InputEvent::TextCommit {
                        text,
                        bracketed_paste_if_multiline,
                    } => {
                        let now_ms = elapsed_ms(session_start).max(1);
                        last_remote_input_ms.store(now_ms, Ordering::Relaxed);
                        if is_locked_flag.load(Ordering::Relaxed) {
                            if !text.is_empty() && !unlock_typing_active.swap(true, Ordering::SeqCst)
                            {
                                let prev_wake = last_lock_wake_ms.load(Ordering::Relaxed);
                                let need_wake = should_wake_lock_curtain(prev_wake, now_ms);
                                last_lock_wake_ms.store(now_ms, Ordering::Relaxed);
                                let plat_u = Arc::clone(&platform);
                                let typing_flag = Arc::clone(&unlock_typing_active);
                                let wake_ref = Arc::clone(&last_lock_wake_ms);
                                // Run Winlogon unlock typing on a dedicated short-lived OS thread
                                // (never Tokio's blocking pool) so SetThreadDesktop stays isolated.
                                if std::thread::Builder::new()
                                    .name("vela-win-unlock".to_string())
                                    .spawn(move || {
                                        let _reset_guard = ResetAtomicBoolOnDrop(typing_flag);
                                        plat_u.inject_winlogon_unlock_text(&text, need_wake, true);
                                        wake_ref.store(
                                            elapsed_ms(session_start).max(1),
                                            Ordering::Relaxed,
                                        );
                                    })
                                    .is_err()
                                {
                                    unlock_typing_active.store(false, Ordering::SeqCst);
                                }
                            }
                        } else {
                            platform.record_remote_input();
                            platform.inject_input(&InputEvent::TextCommit {
                                text,
                                bracketed_paste_if_multiline,
                            });
                        }
                    }
                    other => {
                        last_remote_input_ms
                            .store(elapsed_ms(session_start).max(1), Ordering::Relaxed);
                        platform.record_remote_input();
                        platform.inject_input(&other);
                    }
                },
                ControlMessage::SwitchSpace { direction } => {
                    last_remote_input_ms.store(elapsed_ms(session_start).max(1), Ordering::Relaxed);
                    platform.record_remote_input();
                    platform.switch_space(direction);
                    if !is_locked_flag.load(Ordering::Relaxed) {
                        let _ = auto_follow_tx.try_send(AutoFollowTrigger::AfterInputDelay);
                    }
                }
                ControlMessage::PinchZoom {
                    scale_delta,
                    x_norm,
                    y_norm,
                } => {
                    last_remote_input_ms.store(elapsed_ms(session_start).max(1), Ordering::Relaxed);
                    platform.record_remote_input();
                    platform.pinch_zoom(scale_delta, x_norm, y_norm);
                }
                ControlMessage::WindowListRequest => {
                    push_window_list_and_icons(
                        &session,
                        &platform,
                        &sent_icon_bundles,
                        Some(&known_window_ids),
                        false,
                    )
                    .await?;
                }
                ControlMessage::WindowThumbnailsRequest {
                    max_width,
                    max_height,
                } => {
                    let sess_t = Arc::clone(&session);
                    let plat_t = Arc::clone(&platform);
                    tokio::spawn(async move {
                        let thumbnails = tokio::task::spawn_blocking(move || {
                            plat_t.capture_window_thumbnails(max_width, max_height)
                        })
                        .await
                        .unwrap_or_default();
                        let _ = sess_t
                            .send_control(&ControlMessage::WindowThumbnailsResponse { thumbnails })
                            .await;
                    });
                }
                ControlMessage::PullWindow { window_id } => {
                    let plat_w = Arc::clone(&platform);
                    let _ = tokio::task::spawn_blocking(move || plat_w.pull_window(window_id)).await;
                    push_window_list_and_icons(
                        &session,
                        &platform,
                        &sent_icon_bundles,
                        Some(&known_window_ids),
                        false,
                    )
                    .await?;
                }
                ControlMessage::ReturnWindow { window_id } => {
                    let plat_w = Arc::clone(&platform);
                    let _ =
                        tokio::task::spawn_blocking(move || plat_w.return_window(window_id)).await;
                    push_window_list_and_icons(
                        &session,
                        &platform,
                        &sent_icon_bundles,
                        Some(&known_window_ids),
                        false,
                    )
                    .await?;
                }
                ControlMessage::ReturnAllWindows => {
                    let plat_w = Arc::clone(&platform);
                    let _ = tokio::task::spawn_blocking(move || plat_w.return_all_windows()).await;
                    push_window_list_and_icons(
                        &session,
                        &platform,
                        &sent_icon_bundles,
                        Some(&known_window_ids),
                        false,
                    )
                    .await?;
                }
                ControlMessage::FocusWindow { window_id } => {
                    let plat_w = Arc::clone(&platform);
                    let _ =
                        tokio::task::spawn_blocking(move || plat_w.focus_window(window_id)).await;
                    push_window_list_and_icons(
                        &session,
                        &platform,
                        &sent_icon_bundles,
                        Some(&known_window_ids),
                        false,
                    )
                    .await?;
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
                    if let Some(ctrl) = video_handles.control() {
                        ctrl.request_keyframe();
                    }
                }
                ControlMessage::SetOrientation {
                    orientation,
                    width,
                    height,
                    scale,
                } => {
                    current_req_width = width;
                    current_req_height = height;
                    current_req_scale = scale.clamp(1, 3);
                    current_req_orientation = orientation;

                    // Stop active capture FIRST so DXGI Desktop Duplication releases the output
                    // before ChangeDisplaySettingsExW runs (prevents 2-5s DWM mode-set stall).
                    if has_completed_hello {
                        video_handles.stop().await;
                    }

                    let spec = VirtualDisplaySpec {
                        width,
                        height,
                        refresh_hz: current_target_hz,
                        scale: current_req_scale,
                        orientation,
                        placement: current_placement,
                    };
                    let plat_vdd = Arc::clone(&platform);
                    let vdd_res = tokio::task::spawn_blocking(move || {
                        plat_vdd.ensure_virtual_display(spec)
                    })
                    .await
                    .ok()
                    .flatten();

                    let disp = platform.display_status();
                    let fallback_dev = platform.active_display_device_name();
                    let (enc_w, enc_h, resolved_scale, resolved_orientation, resolved_dev) =
                        resolve_display_geometry(
                            vdd_res.as_ref(),
                            &disp,
                            fallback_dev,
                            width,
                            height,
                        );
                    current_enc_width = enc_w;
                    current_enc_height = enc_h;
                    active_device_name = resolved_dev;
                    has_vdd_flag.store(
                        active_device_name.is_some()
                            && (vdd_res.as_ref().is_some_and(|r| r.is_virtual())
                                || disp.has_virtual_display),
                        Ordering::Relaxed,
                    );

                    session
                        .send_control(&ControlMessage::DisplayChanged {
                            width: enc_w,
                            height: enc_h,
                            scale: resolved_scale,
                            orientation: resolved_orientation,
                        })
                        .await?;

                    if !is_locked_flag.load(Ordering::Relaxed) {
                        platform.inject_input(&InputEvent::PointerMove {
                            x_norm: 0.5,
                            y_norm: 0.5,
                        });
                    }

                    if has_completed_hello {
                        let req = VideoSessionRequest {
                            width: enc_w,
                            height: enc_h,
                            fps: abr.max_fps(),
                            bitrate_kbps: status.bitrate_kbps,
                            codec: current_codec,
                            hide_cursor: client_cursor_enabled,
                            color_mode: current_color_mode,
                            target_device_name: active_device_name.clone(),
                        };
                        video_handles.restart(&session, &platform, req).await;
                    }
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
                    let registered = pending_offers
                        .lock()
                        .map(|mut map| {
                            if map.len() >= MAX_PENDING_FILE_OFFERS
                                && !map.contains_key(&transfer_id)
                            {
                                false
                            } else {
                                map.insert(
                                    transfer_id,
                                    PendingFileOffer {
                                        filename: safe_name.clone(),
                                        size_bytes,
                                        expected_sha256: sha256_hex.trim().to_ascii_lowercase(),
                                    },
                                );
                                true
                            }
                        })
                        .unwrap_or(false);
                    if !registered {
                        session
                            .send_control(&ControlMessage::FileResponse {
                                transfer_id,
                                accepted: false,
                                reason: "too many pending file transfers".to_string(),
                            })
                            .await?;
                        continue;
                    }
                    session
                        .send_control(&ControlMessage::FileResponse {
                            transfer_id,
                            accepted: true,
                            reason: String::new(),
                        })
                        .await?;
                }
                ControlMessage::FileResponse { transfer_id, .. } => {
                    if let Ok(mut map) = pending_offers.lock() {
                        map.remove(&transfer_id);
                    }
                }
                ControlMessage::Ping { ts_us } => {
                    let rtt = session.rtt();
                    let rtt_us = rtt.as_micros().min(u32::MAX as u128) as u32;
                    let action = abr.on_sample(rtt, false);
                    status.rtt_ms = (rtt_us / 1000).max(1);
                    status.bitrate_kbps = action.target_bitrate_kbps;
                    let _ = status_tx.send(status.clone());
                    if let Some(ctrl) = video_handles.control() {
                        ctrl.set_target_bitrate_kbps(action.target_bitrate_kbps);
                        ctrl.set_target_fps(action.target_fps);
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
        Ok(())
    }
    .await;

    // Guaranteed structured session teardown (always runs on disconnect OR control error):
    // 1. Stop every background pump & monitor.
    fast_input_task.abort();
    file_accept_task.abort();
    auto_follow_task.abort();
    if let Some(task) = host_clip_task {
        task.abort();
    }
    platform.stop_focus_prober();
    focus_pump_task.abort();
    platform.stop_active_app_watcher();
    if let Some(task) = active_app_pump_task {
        task.abort();
    }
    platform.stop_lock_monitor();
    if let Some(task) = lock_pump_task {
        let abort_handle = task.abort_handle();
        if tokio::time::timeout(Duration::from_millis(250), task)
            .await
            .is_err()
        {
            abort_handle.abort();
        }
    }
    platform.stop_audio_stream();
    if let Some(task) = audio_pump_task {
        task.abort();
    }
    platform.stop_cursor_tracker();
    if let Some(task) = cursor_pump_task {
        task.abort();
    }
    video_handles.stop().await;

    // 2. Release any held keyboard state, return pulled windows, then restore virtual display.
    platform.release_all_keys();
    let plat_cleanup = Arc::clone(&platform);
    let _ = tokio::task::spawn_blocking(move || {
        plat_cleanup.return_all_windows();
        plat_cleanup.restore_virtual_display();
    })
    .await;

    tokio::time::sleep(Duration::from_millis(10)).await;
    session_result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::MonitorDescriptor;
    use crate::display::vdd::{ActiveVirtualDisplay, VddDriverKind};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use vela_protocol::{
        AudioCodec, FastInputOp, StillFormat, StillFrameHeader, VIDEO_FLAG_KEYFRAME,
        VideoFrameHeader,
    };
    use vela_transport::{ReceivedMedia, connect_race};

    type FocusProbeRecord = (i32, i32, (i32, i32, i32, i32));
    type UnlockTextRecord = (String, bool, bool);

    struct MockPlatform {
        inputs: Mutex<Vec<InputEvent>>,
        unlock_texts: Mutex<Vec<UnlockTextRecord>>,
        unlock_typing_delay_ms: AtomicU64,
        fast_inputs: Mutex<Vec<FastInputPacket>>,
        spaces: Mutex<Vec<i8>>,
        zooms: Mutex<Vec<f32>>,
        clip_texts: Mutex<Vec<String>>,
        clip_images: Mutex<Vec<(String, Vec<u8>)>>,
        audio_on: AtomicBool,
        cursor_on: AtomicBool,
        windows_list: Mutex<Vec<WindowInfo>>,
        blocked_auto_follow_ids: Mutex<HashSet<u32>>,
        pulled: Mutex<Vec<u32>>,
        returned_all_count: AtomicUsize,
        vdd_restored_count: AtomicUsize,
        vdd_specs: Mutex<Vec<VirtualDisplaySpec>>,
        vdd_video_stopped_before_call: Mutex<Vec<Option<bool>>>,
        placements: Mutex<Vec<DisplayPlacement>>,
        video_requests: Mutex<Vec<VideoSessionRequest>>,
        downloads: PathBuf,
        host_clip_tx: broadcast::Sender<String>,
        video_control: Mutex<Option<Arc<CaptureControl>>>,
        focus_probes: Mutex<Vec<FocusProbeRecord>>,
        focus_tx: Mutex<Option<mpsc::Sender<EditableFocusResult>>>,
        require_borrow: AtomicBool,
        borrow_confirmed_count: AtomicUsize,
        remote_input_count: AtomicUsize,
        active_app_tx: Mutex<Option<mpsc::Sender<ActiveAppInfo>>>,
        initial_app: Mutex<Option<ActiveAppInfo>>,
        lock_tx: Mutex<Option<mpsc::Sender<LockStateSnapshot>>>,
        initial_lock: Mutex<LockStateSnapshot>,
        gdi_lock_captures: AtomicUsize,
        emit_synthetic_still: AtomicBool,
    }

    impl MockPlatform {
        fn new() -> Self {
            let (host_clip_tx, _) = broadcast::channel(16);
            Self {
                inputs: Mutex::new(Vec::new()),
                unlock_texts: Mutex::new(Vec::new()),
                unlock_typing_delay_ms: AtomicU64::new(0),
                fast_inputs: Mutex::new(Vec::new()),
                spaces: Mutex::new(Vec::new()),
                zooms: Mutex::new(Vec::new()),
                clip_texts: Mutex::new(Vec::new()),
                clip_images: Mutex::new(Vec::new()),
                audio_on: AtomicBool::new(false),
                cursor_on: AtomicBool::new(false),
                windows_list: Mutex::new(vec![WindowInfo {
                    window_id: 101,
                    pid: 4242,
                    app_name: "Code".into(),
                    bundle_id: "code.exe".into(),
                    title: "Vela - Visual Studio Code".into(),
                    display_index: 0,
                    is_on_virtual_display: true,
                }]),
                blocked_auto_follow_ids: Mutex::new(HashSet::new()),
                pulled: Mutex::new(Vec::new()),
                returned_all_count: AtomicUsize::new(0),
                vdd_restored_count: AtomicUsize::new(0),
                vdd_specs: Mutex::new(Vec::new()),
                vdd_video_stopped_before_call: Mutex::new(Vec::new()),
                placements: Mutex::new(Vec::new()),
                video_requests: Mutex::new(Vec::new()),
                downloads: std::env::temp_dir().join("vela-win-mock-downloads"),
                host_clip_tx,
                video_control: Mutex::new(None),
                focus_probes: Mutex::new(Vec::new()),
                focus_tx: Mutex::new(None),
                require_borrow: AtomicBool::new(false),
                borrow_confirmed_count: AtomicUsize::new(0),
                remote_input_count: AtomicUsize::new(0),
                active_app_tx: Mutex::new(None),
                initial_app: Mutex::new(None),
                lock_tx: Mutex::new(None),
                initial_lock: Mutex::new(LockStateSnapshot::default()),
                gdi_lock_captures: AtomicUsize::new(0),
                emit_synthetic_still: AtomicBool::new(false),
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
        fn inject_winlogon_unlock_text(
            &self,
            text: &str,
            wake_curtain_first: bool,
            press_enter: bool,
        ) {
            let delay_ms = self.unlock_typing_delay_ms.load(Ordering::SeqCst);
            if delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            self.unlock_texts.lock().unwrap().push((
                text.to_string(),
                wake_curtain_first,
                press_enter,
            ));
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
            self.windows_list.lock().unwrap().clone()
        }
        fn pull_window(&self, window_id: u32) {
            self.pulled.lock().unwrap().push(window_id);
            for w in self.windows_list.lock().unwrap().iter_mut() {
                if w.window_id == window_id {
                    w.is_on_virtual_display = true;
                    w.display_index = 0;
                }
            }
        }
        fn should_auto_follow_window(&self, window_id: u32) -> bool {
            window_id != 0
                && !self
                    .blocked_auto_follow_ids
                    .lock()
                    .unwrap()
                    .contains(&window_id)
        }
        fn return_window(&self, _window_id: u32) {}
        fn return_all_windows(&self) {
            self.returned_all_count.fetch_add(1, Ordering::SeqCst);
        }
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
            video_tx: mpsc::Sender<EncodedVideoFrame>,
            still_tx: Option<mpsc::Sender<EncodedStillFrame>>,
        ) -> Option<StartedVideoSession> {
            self.video_requests.lock().unwrap().push(req.clone());
            let ctrl = CaptureControl::new(req.fps, req.bitrate_kbps, req.hide_cursor);
            *self.video_control.lock().unwrap() = Some(Arc::clone(&ctrl));
            let _ = video_tx.try_send(EncodedVideoFrame {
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
            if self.emit_synthetic_still.load(Ordering::SeqCst)
                && let Some(stx) = still_tx
            {
                let _ = stx.try_send(EncodedStillFrame {
                    header: StillFrameHeader {
                        gop_id: 1,
                        frame_id: 1,
                        width: req.width,
                        height: req.height,
                        format: StillFormat::Png,
                    },
                    payload: Bytes::from_static(b"\x89PNGmock-still"),
                });
            }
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
        fn ensure_virtual_display(&self, spec: VirtualDisplaySpec) -> Option<VirtualDisplayResult> {
            let norm = spec.normalized();
            let stopped_before = self
                .video_control
                .lock()
                .unwrap()
                .as_ref()
                .map(|c| c.is_stopped());
            self.vdd_video_stopped_before_call
                .lock()
                .unwrap()
                .push(stopped_before);
            self.vdd_specs.lock().unwrap().push(norm);
            Some(VirtualDisplayResult::VirtualActive(ActiveVirtualDisplay {
                driver: VddDriverKind::SudoVda,
                monitor: MonitorDescriptor {
                    device_name: r"\\.\DISPLAY2".into(),
                    adapter_string: "SudoMaker Virtual Display".into(),
                    is_primary: false,
                    is_virtual: true,
                    left: 1920,
                    top: 1080,
                    width: norm.width,
                    height: norm.height,
                    scale: norm.scale,
                    refresh_hz: norm.refresh_hz,
                },
                applied_spec: norm,
                dpi_applied: true,
            }))
        }
        fn set_display_placement(
            &self,
            placement: DisplayPlacement,
        ) -> Option<VirtualDisplayResult> {
            self.placements.lock().unwrap().push(placement);
            None
        }
        fn active_display_device_name(&self) -> Option<String> {
            Some(r"\\.\DISPLAY2".into())
        }
        fn restore_virtual_display(&self) {
            self.vdd_restored_count.fetch_add(1, Ordering::SeqCst);
        }
        fn query_foreground_app(&self) -> Option<ActiveAppInfo> {
            self.initial_app.lock().unwrap().clone()
        }
        fn start_active_app_watcher(&self, tx: mpsc::Sender<ActiveAppInfo>) {
            *self.active_app_tx.lock().unwrap() = Some(tx);
        }
        fn stop_active_app_watcher(&self) {
            *self.active_app_tx.lock().unwrap() = None;
        }
        fn start_focus_prober(&self, tx: mpsc::Sender<EditableFocusResult>) {
            *self.focus_tx.lock().unwrap() = Some(tx);
        }
        fn probe_editable_focus_after_click(
            &self,
            screen_x: i32,
            screen_y: i32,
            monitor_bounds: (i32, i32, i32, i32),
        ) {
            self.focus_probes
                .lock()
                .unwrap()
                .push((screen_x, screen_y, monitor_bounds));
            if let Some(tx) = self.focus_tx.lock().unwrap().as_ref() {
                let _ = tx.try_send(EditableFocusResult {
                    active: true,
                    y_norm: screen_px_to_norm(screen_x, screen_y, monitor_bounds).1,
                });
            }
        }
        fn stop_focus_prober(&self) {
            *self.focus_tx.lock().unwrap() = None;
        }
        fn record_remote_input(&self) {
            self.remote_input_count.fetch_add(1, Ordering::SeqCst);
        }
        fn check_focus_click(&self, force_borrow: bool) -> FocusDecision {
            if !force_borrow && self.require_borrow.load(Ordering::SeqCst) {
                FocusDecision::RequireBorrow
            } else {
                FocusDecision::Allow
            }
        }
        fn confirm_focus_borrow(&self) {
            self.require_borrow.store(false, Ordering::SeqCst);
            self.borrow_confirmed_count.fetch_add(1, Ordering::SeqCst);
        }
        fn collect_missing_app_icons(
            &self,
            windows: &[WindowInfo],
            sent_bundle_ids: &mut HashSet<String>,
        ) -> Vec<AppIconEntry> {
            let mut out = Vec::new();
            for w in windows {
                if sent_bundle_ids.insert(w.bundle_id.clone()) {
                    out.push(AppIconEntry {
                        bundle_id: w.bundle_id.clone(),
                        png_base64: "iVBORw0KGgo=".into(),
                    });
                }
            }
            out
        }
        fn capture_window_thumbnails(
            &self,
            max_width: u16,
            max_height: u16,
        ) -> Vec<WindowThumbnailEntry> {
            vec![WindowThumbnailEntry {
                window_id: 101,
                width: max_width.min(320),
                height: max_height.min(200),
                jpeg_base64: "iVBORw0KGgo=".into(),
            }]
        }
        fn probe_lock_state(&self) -> LockStateSnapshot {
            self.initial_lock.lock().unwrap().clone()
        }
        fn start_lock_monitor(&self, tx: mpsc::Sender<LockStateSnapshot>) {
            *self.lock_tx.lock().unwrap() = Some(tx);
        }
        fn stop_lock_monitor(&self) {
            *self.lock_tx.lock().unwrap() = None;
        }
        fn capture_lock_screen_frame(
            &self,
            gop_id: u32,
            frame_id: u32,
        ) -> Option<EncodedStillFrame> {
            self.gdi_lock_captures.fetch_add(1, Ordering::SeqCst);
            Some(EncodedStillFrame {
                header: StillFrameHeader {
                    gop_id,
                    frame_id,
                    width: 1920,
                    height: 1080,
                    format: StillFormat::Png,
                },
                payload: Bytes::from_static(b"\x89PNGwinlogon"),
            })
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
    fn collision_safe_file_commit_numbers_duplicates_without_overwriting() {
        assert_eq!(format_collision_safe_name("report.pdf", 0), "report.pdf");
        assert_eq!(
            format_collision_safe_name("report.pdf", 1),
            "report (1).pdf"
        );
        assert_eq!(format_collision_safe_name("README", 2), "README (2)");
        assert_eq!(
            format_collision_safe_name("archive.tar.gz", 1),
            "archive.tar (1).gz"
        );

        let dir =
            std::env::temp_dir().join(format!("vela-session-unique-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let tmp1 = dir.join("tmp1.part");
        std::fs::write(&tmp1, b"first").unwrap();
        let saved1 = commit_received_file_unique(&tmp1, &dir, "report.pdf").unwrap();
        assert_eq!(saved1.file_name().unwrap(), "report.pdf");

        let tmp2 = dir.join("tmp2.part");
        std::fs::write(&tmp2, b"second").unwrap();
        let saved2 = commit_received_file_unique(&tmp2, &dir, "report.pdf").unwrap();
        assert_eq!(saved2.file_name().unwrap(), "report (1).pdf");

        assert_eq!(std::fs::read(&saved1).unwrap(), b"first");
        assert_eq!(std::fs::read(&saved2).unwrap(), b"second");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn file_transfer_correlates_offers_enforces_size_and_avoids_overwrite() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let dl_dir =
            std::env::temp_dir().join(format!("vela-session-xfer-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dl_dir);
        std::fs::create_dir_all(&dl_dir).unwrap();

        let mut platform_raw = MockPlatform::new();
        platform_raw.downloads = dl_dir.clone();
        let platform = Arc::new(platform_raw);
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

        let src_dir = dl_dir.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let f1 = src_dir.join("notes.txt");
        let f2 = src_dir.join("notes_v2.txt");
        std::fs::write(&f1, b"version-one").unwrap();
        std::fs::write(&f2, b"version-two-longer").unwrap();

        // Transfer #1: valid size & SHA -> saved as notes.txt
        let sha1 = sha256_hex_bytes(b"version-one");
        client
            .send_control(&ControlMessage::FileOffer {
                transfer_id: 1,
                filename: "notes.txt".into(),
                size_bytes: 11,
                sha256_hex: sha1,
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::FileResponse {
                transfer_id: 1,
                accepted: true,
                ..
            }
        ));
        client.send_file_stream(1, &f1).await.unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::FileProgress {
                transfer_id: 1,
                done: true,
                ref error,
                ..
            } if error.is_empty()
        ));

        // Transfer #2: same filename -> collision-safe notes (1).txt
        let sha2 = sha256_hex_bytes(b"version-two-longer");
        client
            .send_control(&ControlMessage::FileOffer {
                transfer_id: 2,
                filename: "notes.txt".into(),
                size_bytes: 18,
                sha256_hex: sha2,
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::FileResponse {
                transfer_id: 2,
                accepted: true,
                ..
            }
        ));
        client.send_file_stream(2, &f2).await.unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::FileProgress {
                transfer_id: 2,
                done: true,
                ref error,
                ..
            } if error.is_empty()
        ));

        // Transfer #3: size mismatch -> rejected with error, not saved
        client
            .send_control(&ControlMessage::FileOffer {
                transfer_id: 3,
                filename: "bad.txt".into(),
                size_bytes: 999,
                sha256_hex: String::new(),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::FileResponse {
                transfer_id: 3,
                accepted: true,
                ..
            }
        ));
        client.send_file_stream(3, &f1).await.unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::FileProgress {
                transfer_id: 3,
                done: false,
                ref error,
                ..
            } if error.contains("size mismatch")
        ));

        assert_eq!(
            std::fs::read(dl_dir.join("notes.txt")).unwrap(),
            b"version-one"
        );
        assert_eq!(
            std::fs::read(dl_dir.join("notes (1).txt")).unwrap(),
            b"version-two-longer"
        );
        assert!(!dl_dir.join("bad.txt").exists());

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
        let _ = std::fs::remove_dir_all(&dl_dir);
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

    #[test]
    fn non_drag_click_threshold_enforces_8px_radius() {
        assert!(is_non_drag_click((100, 100), (108, 100)));
        assert!(is_non_drag_click((100, 100), (105, 106))); // sqrt(25+36) = 7.81 <= 8
        assert!(!is_non_drag_click((100, 100), (109, 100)));
        assert!(!is_non_drag_click((100, 100), (106, 106))); // sqrt(72) = 8.48 > 8
    }

    #[tokio::test]
    async fn full_quic_windows_session_streams_video_audio_cursor_fast_input_and_clipboard() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let platform = Arc::new(MockPlatform::new());
        platform.emit_synthetic_still.store(true, Ordering::SeqCst);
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
                display_width: 2560,
                display_height: 1600,
                scale: 2,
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

        let initial_lock = client.recv_control().await.unwrap();
        assert_eq!(
            initial_lock,
            ControlMessage::ScreenLockState {
                locked: false,
                screen_sharing_available: false,
                suggested_username: String::new(),
            }
        );

        // Video + StillFrame streams started immediately on Hello
        let mut saw_video = false;
        let mut saw_still = false;
        for _ in 0..2 {
            let media = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
                .await
                .expect("media timeout")
                .expect("media frame");
            match media {
                ReceivedMedia::Video { header, .. } => {
                    assert!(header.is_keyframe());
                    assert_eq!(header.width, 2560);
                    saw_video = true;
                }
                ReceivedMedia::Still { header, .. } => {
                    assert_eq!(header.format, StillFormat::Png);
                    assert_eq!(header.width, 2560);
                    saw_still = true;
                }
                _ => {}
            }
        }
        assert!(saw_video && saw_still);

        // ClientCapabilities -> enables 120Hz cap + placement + hides video cursor + streams cursor update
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
        assert!(platform.remote_input_count.load(Ordering::SeqCst) >= 1);

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        assert!(!platform.audio_on.load(Ordering::SeqCst));
        assert!(!platform.cursor_on.load(Ordering::SeqCst));
        assert_eq!(platform.returned_all_count.load(Ordering::SeqCst), 1);
        assert_eq!(platform.vdd_restored_count.load(Ordering::SeqCst), 1);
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

    #[tokio::test]
    async fn t1_t2_t3_integration_vdd_color_mode_ux_icons_thumbnails_and_winlogon_lock() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let platform = Arc::new(MockPlatform::new());
        *platform.initial_app.lock().unwrap() = Some(ActiveAppInfo {
            bundle_id: "windowsterminal.exe".into(),
            app_name: "WindowsTerminal".into(),
            is_terminal: true,
        });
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

        // 1. Handshake -> HelloAck, HostCapabilities, ScreenLockState, ActiveAppChanged
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Phone".into(),
                width: 1260,
                height: 2800,
                scale: 2,
                orientation: Orientation::Portrait,
                prefer_codec: VideoCodec::Hevc,
            })
            .await
            .unwrap();

        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::HelloAck {
                display_width: 1260,
                display_height: 2800,
                orientation: Orientation::Portrait,
                ..
            }
        ));
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::HostCapabilities { .. }
        ));
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::ScreenLockState { locked: false, .. }
        ));
        assert_eq!(
            client.recv_control().await.unwrap(),
            ControlMessage::ActiveAppChanged {
                bundle_id: "windowsterminal.exe".into(),
                app_name: "WindowsTerminal".into(),
                is_terminal: true,
            }
        );

        // Drain initial IDR
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();

        // 2. Orientation change + DisplayPlacementControl + VideoQualityControl (10-bit P010)
        client
            .send_control(&ControlMessage::DisplayPlacementControl {
                placement: "left".into(),
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::SetOrientation {
                orientation: Orientation::Landscape,
                width: 2800,
                height: 1260,
                scale: 2,
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged {
                width: 2800,
                height: 1260,
                orientation: Orientation::Landscape,
                ..
            }
        ));
        // Restarted capture emits fresh IDR with rotated dimensions
        let rotated_video = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            rotated_video,
            ReceivedMedia::Video { header, .. } if header.width == 2800 && header.height == 1260
        ));

        client
            .send_control(&ControlMessage::VideoQualityControl {
                color_mode: "10bit_420".into(),
            })
            .await
            .unwrap();
        let ten_bit_video = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(ten_bit_video, ReceivedMedia::Video { .. }));
        {
            let reqs = platform.video_requests.lock().unwrap();
            assert_eq!(reqs.last().unwrap().color_mode, VideoColorMode::Hdr10Bit420);
            assert_eq!(
                reqs.last().unwrap().target_device_name.as_deref(),
                Some(r"\\.\DISPLAY2")
            );
        }

        // 3. Focus-borrow protection + ConfirmFocusBorrow -> triggers editable focus probe -> TextInputFocus
        platform.require_borrow.store(true, Ordering::SeqCst);
        client
            .send_control(&ControlMessage::Input(InputEvent::PointerButton {
                x_norm: 0.5,
                y_norm: 0.4,
                button: MouseButton::Left,
                down: true,
                use_current_pos: false,
            }))
            .await
            .unwrap();
        // Matching release must be suppressed while borrow was required
        client
            .send_control(&ControlMessage::Input(InputEvent::PointerButton {
                x_norm: 0.5,
                y_norm: 0.4,
                button: MouseButton::Left,
                down: false,
                use_current_pos: false,
            }))
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::FocusRequiredNotice { x_norm, y_norm, .. }
                if (x_norm - 0.5).abs() < 1e-4 && (y_norm - 0.4).abs() < 1e-4
        ));
        {
            let inputs = platform.inputs.lock().unwrap();
            // Only the 2 automatic center cursor warps (Hello + SetOrientation) were injected;
            // the suppressed PointerButton click must NOT have been dispatched.
            assert!(
                inputs
                    .iter()
                    .all(|ev| matches!(ev, InputEvent::PointerMove { x_norm, y_norm } if (*x_norm - 0.5).abs() < 1e-4 && (*y_norm - 0.5).abs() < 1e-4))
            );
            assert_eq!(inputs.len(), 2);
        }

        client
            .send_control(&ControlMessage::Input(InputEvent::ConfirmFocusBorrow {
                x_norm: 0.5,
                y_norm: 0.4,
                button: MouseButton::Left,
            }))
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::TextInputFocus { active: true, .. }
        ));
        assert_eq!(platform.borrow_confirmed_count.load(Ordering::SeqCst), 1);

        // 4. WindowListRequest -> WindowListResponse + AppIconsResponse (deduplicated on second pull)
        client
            .send_control(&ControlMessage::WindowListRequest)
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::WindowListResponse { windows } if windows.len() == 1
        ));
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::AppIconsResponse { icons } if icons.len() == 1 && icons[0].bundle_id == "code.exe"
        ));

        // PullWindow automatically pushes refreshed WindowListResponse without duplicating icon
        client
            .send_control(&ControlMessage::PullWindow { window_id: 101 })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::WindowListResponse { windows } if windows.len() == 1
        ));
        assert_eq!(*platform.pulled.lock().unwrap(), vec![101]);

        // WindowThumbnailsRequest -> WindowThumbnailsResponse
        client
            .send_control(&ControlMessage::WindowThumbnailsRequest {
                max_width: 360,
                max_height: 260,
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::WindowThumbnailsResponse { thumbnails } if thumbnails.len() == 1
        ));

        // 5. Lock-screen transition (SYSTEM mode) -> ScreenLockState + live GDI StillFrame + unlock IDR
        {
            let lock_tx = platform.lock_tx.lock().unwrap().clone().unwrap();
            lock_tx
                .send(LockStateSnapshot {
                    locked: true,
                    secure_desktop: true,
                    desktop_name: "Winlogon".into(),
                    service_unlock_available: true,
                    suggested_username: "DemoUser".into(),
                })
                .await
                .unwrap();
        }
        assert_eq!(
            client.recv_control().await.unwrap(),
            ControlMessage::ScreenLockState {
                locked: true,
                screen_sharing_available: true,
                suggested_username: "DemoUser".into(),
            }
        );
        let gdi_still = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("winlogon GDI still timeout")
            .expect("winlogon GDI still");
        assert!(matches!(
            gdi_still,
            ReceivedMedia::Still { header, payload }
                if header.format == StillFormat::Png && &payload[..] == b"\x89PNGwinlogon"
        ));

        let kf_before_unlock = platform
            .video_control
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .keyframe_generation();
        {
            let lock_tx = platform.lock_tx.lock().unwrap().clone().unwrap();
            lock_tx.send(LockStateSnapshot::default()).await.unwrap();
        }
        assert_eq!(
            client.recv_control().await.unwrap(),
            ControlMessage::ScreenLockState {
                locked: false,
                screen_sharing_available: false,
                suggested_username: String::new(),
            }
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
        let kf_after_unlock = platform
            .video_control
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .keyframe_generation();
        assert!(kf_after_unlock > kf_before_unlock);
        // Unlock transition also warps cursor to center (0.5, 0.5) of active display.
        assert!(matches!(
            platform.inputs.lock().unwrap().last(),
            Some(InputEvent::PointerMove { x_norm, y_norm })
                if (*x_norm - 0.5).abs() < 1e-4 && (*y_norm - 0.5).abs() < 1e-4
        ));

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        assert_eq!(platform.returned_all_count.load(Ordering::SeqCst), 1);
        assert_eq!(platform.vdd_restored_count.load(Ordering::SeqCst), 1);
        assert_eq!(
            *platform.placements.lock().unwrap(),
            vec![DisplayPlacement::Left]
        );
        // SetOrientation stopped active capture BEFORE calling ensure_virtual_display.
        assert_eq!(
            *platform.vdd_video_stopped_before_call.lock().unwrap(),
            vec![None, Some(true)]
        );
        server.close();
    }

    #[test]
    fn wake_cooldown_and_remote_input_window_helpers_enforce_bounds() {
        assert!(should_wake_lock_curtain(0, 100));
        assert!(!should_wake_lock_curtain(100, 3_600));
        assert!(should_wake_lock_curtain(100, 3_601));

        assert!(!is_remote_input_recent(0, 500));
        assert!(is_remote_input_recent(100, 4_099));
        assert!(!is_remote_input_recent(100, 4_100));
    }

    #[tokio::test]
    async fn winlogon_unlock_routes_hardware_typing_suppresses_trailing_return_and_warps_on_unlock()
    {
        use crate::keymap::mac_modifiers;
        use crate::lock_screen::MAC_KEYCODE_FORWARD_DELETE;

        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let platform = Arc::new(MockPlatform::new());
        *platform.initial_lock.lock().unwrap() = LockStateSnapshot {
            locked: true,
            secure_desktop: true,
            desktop_name: "Winlogon".into(),
            service_unlock_available: true,
            suggested_username: "DemoUser".into(),
        };
        platform.unlock_typing_delay_ms.store(120, Ordering::SeqCst);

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
                client_name: "Phone".into(),
                width: 1600,
                height: 2560,
                scale: 2,
                orientation: Orientation::Portrait,
                prefer_codec: VideoCodec::Hevc,
            })
            .await
            .unwrap();
        let _ = client.recv_control().await.unwrap(); // HelloAck
        let _ = client.recv_control().await.unwrap(); // HostCapabilities
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::ScreenLockState { locked: true, .. }
        ));
        // When initially locked, Hello must NOT warp cursor onto desktop.
        assert!(platform.inputs.lock().unwrap().is_empty());

        // 1. TextCommit while locked (never woken) -> wake_curtain_first=true, press_enter=true.
        //    Immediate trailing Return key (mac_keycode=36) must be suppressed while typing is active.
        client
            .send_control(&ControlMessage::Input(InputEvent::TextCommit {
                text: "123456".into(),
                bracketed_paste_if_multiline: false,
            }))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Input(InputEvent::Key {
                mac_keycode: MAC_KEYCODE_RETURN,
                modifiers: 0,
                down: true,
            }))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Input(InputEvent::Key {
                mac_keycode: MAC_KEYCODE_RETURN,
                modifiers: 0,
                down: false,
            }))
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(220)).await;
        {
            let unlocks = platform.unlock_texts.lock().unwrap();
            assert_eq!(unlocks.len(), 1);
            assert_eq!(unlocks[0], ("123456".to_string(), true, true));
        }
        // Trailing Return must NOT have been forwarded to inject_input.
        assert!(platform.inputs.lock().unwrap().is_empty());

        // 2. Explicit SAS chord updates last_lock_wake_ms -> immediate retry uses wake_curtain_first=false.
        platform.unlock_typing_delay_ms.store(0, Ordering::SeqCst);
        client
            .send_control(&ControlMessage::Input(InputEvent::Key {
                mac_keycode: MAC_KEYCODE_FORWARD_DELETE,
                modifiers: mac_modifiers::CONTROL | mac_modifiers::OPTION,
                down: true,
            }))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Input(InputEvent::TextCommit {
                text: "Pass!9".into(),
                bracketed_paste_if_multiline: false,
            }))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        {
            let unlocks = platform.unlock_texts.lock().unwrap();
            assert_eq!(unlocks.len(), 2);
            assert_eq!(unlocks[1], ("Pass!9".to_string(), false, true));
        }

        // 3. Unlock transition warps cursor to (0.5, 0.5).
        {
            let lock_tx = platform.lock_tx.lock().unwrap().clone().unwrap();
            lock_tx.send(LockStateSnapshot::default()).await.unwrap();
        }
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::ScreenLockState { locked: false, .. }
        ));
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(matches!(
            platform.inputs.lock().unwrap().last(),
            Some(InputEvent::PointerMove { x_norm, y_norm })
                if (*x_norm - 0.5).abs() < 1e-4 && (*y_norm - 0.5).abs() < 1e-4
        ));

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
    }

    #[tokio::test]
    async fn refresh_rate_stops_capture_before_vdd_and_auto_follow_pulls_new_windows_safely() {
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
                client_name: "Tablet".into(),
                width: 2560,
                height: 1600,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
            })
            .await
            .unwrap();
        let _ = client.recv_control().await.unwrap(); // HelloAck
        let _ = client.recv_control().await.unwrap(); // HostCapabilities
        let _ = client.recv_control().await.unwrap(); // ScreenLockState
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();

        // 1. RefreshRateControl must stop capture BEFORE calling ensure_virtual_display, then restart.
        client
            .send_control(&ControlMessage::RefreshRateControl { target_hz: 120 })
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            *platform.vdd_video_stopped_before_call.lock().unwrap(),
            vec![None, Some(true)]
        );

        // 2. When physical human HID is active (require_borrow=true), a newly opened physical window
        //    must NOT be stolen when ActiveAppChanged fires.
        platform.require_borrow.store(true, Ordering::SeqCst);
        platform.windows_list.lock().unwrap().push(WindowInfo {
            window_id: 202,
            pid: 5000,
            app_name: "Notepad".into(),
            bundle_id: "notepad.exe".into(),
            title: "Local User Note".into(),
            display_index: 1,
            is_on_virtual_display: false,
        });
        {
            let app_tx = platform.active_app_tx.lock().unwrap().clone().unwrap();
            app_tx
                .send(ActiveAppInfo {
                    bundle_id: "notepad.exe".into(),
                    app_name: "Notepad".into(),
                    is_terminal: false,
                })
                .await
                .unwrap();
        }
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::ActiveAppChanged { bundle_id, .. } if bundle_id == "notepad.exe"
        ));
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(platform.pulled.lock().unwrap().is_empty());

        // 3. When physical HID is idle and remote clicks, a brand-new window (>=200x120) spawned on
        //    the primary monitor auto-follows after 300ms (while tiny popup 304 is ignored).
        platform.require_borrow.store(false, Ordering::SeqCst);
        platform.blocked_auto_follow_ids.lock().unwrap().insert(304);
        platform.windows_list.lock().unwrap().push(WindowInfo {
            window_id: 303,
            pid: 6000,
            app_name: "Chrome".into(),
            bundle_id: "chrome.exe".into(),
            title: "Docs - Google Chrome".into(),
            display_index: 1,
            is_on_virtual_display: false,
        });
        platform.windows_list.lock().unwrap().push(WindowInfo {
            window_id: 304,
            pid: 6001,
            app_name: "Popup".into(),
            bundle_id: "popup.exe".into(),
            title: "Tiny Toast".into(),
            display_index: 1,
            is_on_virtual_display: false,
        });
        client
            .send_control(&ControlMessage::Input(InputEvent::Key {
                mac_keycode: 0,
                modifiers: 0,
                down: true,
            }))
            .await
            .unwrap();

        let pushed_list = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .expect("auto-follow WindowListResponse timeout")
            .expect("auto-follow WindowListResponse");
        assert!(matches!(
            pushed_list,
            ControlMessage::WindowListResponse { ref windows }
                if windows.iter().any(|w| w.window_id == 303 && w.is_on_virtual_display)
        ));
        // Only 303 was auto-pulled (not 202 opened by physical human, and not tiny popup 304).
        assert_eq!(*platform.pulled.lock().unwrap(), vec![303]);

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
    }
}
