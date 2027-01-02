//! Async QUIC session controller over `vela_transport::VelaServer`.
//!
//! Decomposed cleanly into cohesive submodules:
//! - [`file_transfer`]: Serialized `FileOffer` correlation, size/SHA-256 verification, and
//!   collision-safe atomic commits (`name (1).ext`).
//! - [`input_worker`]: Coordinate transforms, focus-borrow suppression, Winlogon unlock thread
//!   isolation, and binary `FastInputPacket` (`0x05`) streaming.
//! - [`workspace_profile`]: Per-client adaptive workspace profiles (`workspace-profiles.json`).
//! - [`telemetry`]: Opt-in zero-allocation Glass-to-Glass latency & encode/RTT ring buffers.

pub mod client_mic;
pub mod file_transfer;
pub mod input_worker;
pub mod telemetry;
pub mod workspace_profile;

pub use client_mic::{ClientMicReceiver, ClientMicStats, MAX_CLIENT_MIC_FRAME_BYTES};
pub use file_transfer::{
    MAX_INCOMING_FILE_BYTES, MAX_PENDING_FILE_OFFERS, PendingFileOffer, PendingFileOfferRegistry,
    commit_received_file_unique, format_collision_safe_name, sanitize_offer_filename,
};
pub use input_worker::{
    AUTO_FOLLOW_REMOTE_WINDOW_MS, LOCK_WAKE_COOLDOWN_MS, MAX_CLICK_DRAG_DISTANCE_PX,
    is_non_drag_click, is_remote_input_recent, norm_to_screen_px, screen_px_to_norm,
    should_wake_lock_curtain,
};
pub use telemetry::{
    DIAGNOSTICS_ENV_VAR, LATENCY_RING_CAPACITY, LatencyPercentiles, SessionTelemetry,
    TELEMETRY_REPORT_SCHEMA_VERSION, TelemetryReport, TelemetrySnapshot, ZeroAllocLatencyRing,
    diagnostics_enabled_from_env, parse_diagnostics_env,
};
pub use workspace_profile::{
    MAX_WORKSPACE_PROFILES, WorkspaceProfile, WorkspaceProfileStore,
    default_workspace_profiles_path, normalize_client_key,
};

use crate::capture::{
    CaptureColorProfile, CaptureControl, CaptureTargetEvent, EncodedStillFrame, EncodedVideoFrame,
    VideoColorMode, compute_encode_dimensions, resolve_capture_color_profile,
};
use crate::clipboard::ClipboardDedupRing;
use crate::display::vdd::{
    DisplayPlacement, VirtualDisplayResult, VirtualDisplaySpec, normalize_target_dimensions,
};
use crate::display::{
    DisplayModeStatus, DisplayTargetRequest, MonitorDescriptor, SharedDisplayGeometry,
    build_host_display_list_with_virtual_hint, display_id_for_device, parse_display_target,
    resolve_display_target, sanitize_display_target,
};
use crate::gamepad::{
    ActiveGamepadSummary, GamepadRumbleEvent, GamepadStatusSnapshot, VIGEMBUS_MISSING_MESSAGE,
};
use crate::lock_screen::{
    DesktopCapabilities, DesktopCoordinator, DesktopState, DesktopSwitchPolicy,
    DesktopTransitionAction, LockStateSnapshot,
};
use crate::windows_mgr::interaction::{ActiveAppInfo, EditableFocusResult, FocusDecision};
use crate::windows_mgr::{
    DisplayPlacementBounds, MoveWindowOutcome, RawSpatialWindow, WindowSpatialTracker,
    build_window_location_entries, display_placement_bounds_from_monitors,
    resolve_window_id_in_locations, select_activated_follow_window_id,
    select_auto_follow_window_ids, should_auto_follow_hwnd,
};
#[cfg(test)]
use crate::windows_mgr::{SavedWindowRect, resolve_strict_display_target};
use anyhow::Result;
use base64::Engine as _;
use bytes::{BufMut, Bytes, BytesMut};
use input_worker::{
    FastInputTaskHooks, SessionInputState, elapsed_ms, spawn_fast_input_task_with_hooks,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{info, warn};
use vela_protocol::{
    AppIconEntry, AssetFrameHeader, AssetKind, AudioCodec, ControlMessage, CursorUpdateHeader,
    DisplayThumbnailEntry, FastInputPacket, GamepadKind, GuideAnnotation, InputEvent,
    MEDIA_CAP_AUDIO_DATAGRAM_V1, MEDIA_CAP_BINARY_ASSET_OFFLOAD_V1, MEDIA_CAP_INPUT_BUNDLE_V1,
    Orientation, PROTOCOL_EXTENSION_VERSION_V5, PROTOCOL_VERSION, StillFormat, VideoCodec,
    WindowInfo, WindowLocationEntry, WindowThumbnailEntry,
};
use vela_transport::abr::{ABR_HARD_MAX_KBPS, AbrAction, TransportStatsSample};
use vela_transport::rtc::VideoTransportMode;
use vela_transport::{
    ClientPermissionTier, HostAuthManager, InitialVideoCapabilities, VelaServer, VelaSession,
};

/// Maximum decoded clipboard image size (16 MiB).
pub const MAX_CLIPBOARD_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// Bidirectional media capability flags advertised by Windows Host in `MediaCapabilitiesV2`.
pub const HOST_MEDIA_CAPABILITIES_V2_FLAGS: u32 =
    MEDIA_CAP_AUDIO_DATAGRAM_V1 | MEDIA_CAP_INPUT_BUNDLE_V1 | MEDIA_CAP_BINARY_ASSET_OFFLOAD_V1;
/// `AssetFrameHeader.flags` bit tagging a display thumbnail carried over `AssetKind::WindowThumbnail`.
pub const BINARY_ASSET_FLAG_DISPLAY_THUMBNAIL: u16 = 0x0001;

/// Encodes an offloaded `AssetKind::AppIcon` payload: `[bundle_len: u16 BE][bundle UTF-8][raw PNG]`.
pub fn encode_app_icon_binary_asset(bundle_id: &str, raw_png: &[u8]) -> Option<(u64, Bytes)> {
    let id_bytes = bundle_id.as_bytes();
    let id_len = u16::try_from(id_bytes.len()).ok()?;
    if raw_png.is_empty() {
        return None;
    }
    let mut out = BytesMut::with_capacity(2 + id_bytes.len() + raw_png.len());
    out.put_u16(id_len);
    out.extend_from_slice(id_bytes);
    out.extend_from_slice(raw_png);
    Some((crate::cursor::fnv1a64(id_bytes), out.freeze()))
}

/// Encodes an offloaded `AssetKind::WindowThumbnail` payload: `[width: u16 BE][height: u16 BE][raw bytes]`.
pub fn encode_window_thumbnail_binary_asset(
    width: u16,
    height: u16,
    raw_image: &[u8],
) -> Option<Bytes> {
    if raw_image.is_empty() {
        return None;
    }
    let mut out = BytesMut::with_capacity(4 + raw_image.len());
    out.put_u16(width);
    out.put_u16(height);
    out.extend_from_slice(raw_image);
    Some(out.freeze())
}

/// Encodes an offloaded display thumbnail (`AssetKind::WindowThumbnail`, `flags = 0x0001`):
/// `[display_id_len: u16 BE][display_id UTF-8][width: u16 BE][height: u16 BE][raw bytes]`.
pub fn encode_display_thumbnail_binary_asset(
    display_id: &str,
    width: u16,
    height: u16,
    raw_image: &[u8],
) -> Option<(u64, Bytes)> {
    let id_bytes = display_id.as_bytes();
    let id_len = u16::try_from(id_bytes.len()).ok()?;
    if raw_image.is_empty() {
        return None;
    }
    let mut out = BytesMut::with_capacity(6 + id_bytes.len() + raw_image.len());
    out.put_u16(id_len);
    out.extend_from_slice(id_bytes);
    out.put_u16(width);
    out.put_u16(height);
    out.extend_from_slice(raw_image);
    Some((crate::cursor::fnv1a64(id_bytes), out.freeze()))
}

/// Encodes an offloaded `AssetKind::ClipboardImage` payload:
/// `[mime_len: u16 BE][mime UTF-8][hash_len: u16 BE][content_hash UTF-8][raw bytes]`.
pub fn encode_clipboard_image_binary_asset(
    mime: &str,
    content_hash: &str,
    raw_image: &[u8],
) -> Option<(u64, Bytes)> {
    let mime_bytes = mime.as_bytes();
    let hash_bytes = content_hash.as_bytes();
    let mime_len = u16::try_from(mime_bytes.len()).ok()?;
    let hash_len = u16::try_from(hash_bytes.len()).ok()?;
    if raw_image.is_empty() {
        return None;
    }
    let mut out =
        BytesMut::with_capacity(4 + mime_bytes.len() + hash_bytes.len() + raw_image.len());
    out.put_u16(mime_len);
    out.extend_from_slice(mime_bytes);
    out.put_u16(hash_len);
    out.extend_from_slice(hash_bytes);
    out.extend_from_slice(raw_image);
    Some((crate::cursor::fnv1a64(hash_bytes), out.freeze()))
}

/// Decodes an offloaded `AssetKind::ClipboardImage` payload into `(mime, content_hash, raw_image)`.
pub fn decode_clipboard_image_binary_asset(payload: &[u8]) -> Option<(String, String, Bytes)> {
    if payload.len() < 4 {
        return None;
    }
    let mime_len = usize::from(u16::from_be_bytes([payload[0], payload[1]]));
    let mime_end = 2usize.checked_add(mime_len)?;
    if mime_end + 2 > payload.len() {
        return None;
    }
    let mime = std::str::from_utf8(&payload[2..mime_end]).ok()?.to_string();
    let hash_len = usize::from(u16::from_be_bytes([
        payload[mime_end],
        payload[mime_end + 1],
    ]));
    let hash_start = mime_end + 2;
    let hash_end = hash_start.checked_add(hash_len)?;
    if hash_end >= payload.len() {
        return None;
    }
    let content_hash = std::str::from_utf8(&payload[hash_start..hash_end])
        .ok()?
        .to_string();
    let raw = Bytes::copy_from_slice(&payload[hash_end..]);
    if raw.is_empty() {
        return None;
    }
    Some((mime, content_hash, raw))
}

#[inline]
fn peer_supports_binary_asset_offload(session: &VelaSession) -> bool {
    (session.peer_media_flags() & MEDIA_CAP_BINARY_ASSET_OFFLOAD_V1) != 0
}

async fn send_app_icons_or_offload(
    session: &Arc<VelaSession>,
    icons: Vec<AppIconEntry>,
) -> Result<()> {
    if icons.is_empty() {
        return Ok(());
    }
    if peer_supports_binary_asset_offload(session) {
        for icon in icons {
            let Ok(raw_png) = base64::engine::general_purpose::STANDARD.decode(&icon.png_base64)
            else {
                continue;
            };
            let Some((asset_id, payload)) = encode_app_icon_binary_asset(&icon.bundle_id, &raw_png)
            else {
                continue;
            };
            session
                .send_binary_asset(
                    AssetFrameHeader {
                        asset_kind: AssetKind::AppIcon,
                        asset_id,
                        flags: 0,
                        payload_len: payload.len() as u32,
                    },
                    payload,
                )
                .await?;
        }
        return Ok(());
    }
    session
        .send_control(&ControlMessage::AppIconsResponse { icons })
        .await?;
    Ok(())
}

async fn send_window_thumbnails_or_offload(
    session: &Arc<VelaSession>,
    thumbnails: Vec<WindowThumbnailEntry>,
) -> Result<()> {
    if peer_supports_binary_asset_offload(session) && !thumbnails.is_empty() {
        for thumb in thumbnails {
            let Ok(raw_img) = base64::engine::general_purpose::STANDARD.decode(&thumb.jpeg_base64)
            else {
                continue;
            };
            let Some(payload) =
                encode_window_thumbnail_binary_asset(thumb.width, thumb.height, &raw_img)
            else {
                continue;
            };
            session
                .send_binary_asset(
                    AssetFrameHeader {
                        asset_kind: AssetKind::WindowThumbnail,
                        asset_id: u64::from(thumb.window_id),
                        flags: 0,
                        payload_len: payload.len() as u32,
                    },
                    payload,
                )
                .await?;
        }
        return Ok(());
    }
    session
        .send_control(&ControlMessage::WindowThumbnailsResponse { thumbnails })
        .await?;
    Ok(())
}

async fn send_display_thumbnails_or_offload(
    session: &Arc<VelaSession>,
    thumbnails: Vec<DisplayThumbnailEntry>,
) -> Result<()> {
    if peer_supports_binary_asset_offload(session) && !thumbnails.is_empty() {
        for thumb in thumbnails {
            let Ok(raw_img) = base64::engine::general_purpose::STANDARD.decode(&thumb.jpeg_base64)
            else {
                continue;
            };
            let Some((asset_id, payload)) = encode_display_thumbnail_binary_asset(
                &thumb.display_id,
                thumb.width,
                thumb.height,
                &raw_img,
            ) else {
                continue;
            };
            session
                .send_binary_asset(
                    AssetFrameHeader {
                        asset_kind: AssetKind::WindowThumbnail,
                        asset_id,
                        flags: BINARY_ASSET_FLAG_DISPLAY_THUMBNAIL,
                        payload_len: payload.len() as u32,
                    },
                    payload,
                )
                .await?;
        }
        return Ok(());
    }
    session
        .send_control(&ControlMessage::DisplayThumbnailsResponse { thumbnails })
        .await?;
    Ok(())
}

/// Sends an outbound clipboard image over low-priority `BinaryAsset (0x07)` when negotiated
/// (raw bytes, zero base64 bloat), falling back to Stream 0 `ControlMessage::ClipboardImage` for
/// legacy v0.8.x peers.
pub async fn send_clipboard_image_or_offload(
    session: &Arc<VelaSession>,
    mime: &str,
    raw_image: &[u8],
    content_hash: &str,
) -> Result<()> {
    if raw_image.is_empty() || raw_image.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return Ok(());
    }
    if peer_supports_binary_asset_offload(session)
        && let Some((asset_id, payload)) =
            encode_clipboard_image_binary_asset(mime, content_hash, raw_image)
    {
        session
            .send_binary_asset(
                AssetFrameHeader {
                    asset_kind: AssetKind::ClipboardImage,
                    asset_id,
                    flags: 0,
                    payload_len: payload.len() as u32,
                },
                payload,
            )
            .await?;
        return Ok(());
    }
    session
        .send_control(&ControlMessage::ClipboardImage {
            mime: mime.to_string(),
            data_base64: base64::engine::general_purpose::STANDARD.encode(raw_image),
            content_hash: content_hash.to_string(),
        })
        .await?;
    Ok(())
}
/// Target active-change poll cadence for the Winlogon GDI lock-screen still pump (~6 FPS).
pub const LOCK_GDI_FALLBACK_INTERVAL: Duration = Duration::from_millis(166);
/// Faster active-change poll cadence (~10 FPS) during UAC `DesktopState::SecurePrompt` while
/// pixels are changing or input is arriving (still 0 FPS when static via content-hash dedup).
pub const UAC_GDI_ACTIVE_INTERVAL: Duration = Duration::from_millis(100);
/// Reduced poll cadence once the Winlogon lock screen has stayed visually unchanged for >=2 ticks.
pub const LOCK_GDI_IDLE_POLL_INTERVAL: Duration = Duration::from_millis(350);
/// Upper bound on WAN backpressure pacing between consecutive lock-screen still transmissions.
pub const LOCK_GDI_MAX_PACED_INTERVAL: Duration = Duration::from_millis(1_000);
/// Send-duration threshold above which `LockGdiPump` adds >=50% wire headroom for QUIC Stream 0.
pub const LOCK_GDI_WAN_PACE_THRESHOLD: Duration = Duration::from_millis(80);
/// Debounce delay after a remote click/key/shortcut before checking for newly opened windows.
pub const AUTO_FOLLOW_INPUT_DELAY: Duration = Duration::from_millis(220);
/// Grace window keeping WGC/DXGI + Media Foundation capture warm (`CaptureControl::set_paused(true)`)
/// on `VideoStreamControl { paused: true }` for sub-20ms fast IDR resume before tearing down to 0 idle footprint.
pub const WARM_PAUSE_GRACE_DURATION: Duration = Duration::from_secs(30);
/// Bounded join timeout when stopping a capture worker during display switches or session teardown
/// so a wedged WGC/DXGI/MF COM call during a Windows topology change can never deadlock the session
/// control loop or trigger QUIC idle-timeout disconnect.
pub const CAPTURE_STOP_JOIN_TIMEOUT: Duration = Duration::from_millis(5_000);

#[derive(Default)]
struct SessionControlInner {
    active: Option<Arc<VelaSession>>,
    in_session: bool,
}

/// Shared handle allowing the desktop UI/tray and exit hooks to disconnect the active session
/// cleanly and await structured teardown completion without racing dual teardowns.
#[derive(Clone, Default)]
pub struct SessionControlHandle {
    inner: Arc<(Mutex<SessionControlInner>, Condvar)>,
}

impl SessionControlHandle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_active(&self, session: Option<Arc<VelaSession>>) {
        let (lock, cvar) = &*self.inner;
        if let Ok(mut guard) = lock.lock() {
            let ended = session.is_none();
            guard.in_session = !ended;
            guard.active = session;
            if ended {
                cvar.notify_all();
            }
        }
    }

    /// Closes the currently active client session, if any. Returns `true` if a session was closed.
    pub fn disconnect_active(&self) -> bool {
        let (lock, _) = &*self.inner;
        let active = lock.lock().ok().and_then(|mut g| g.active.take());
        if let Some(sess) = active {
            sess.close();
            true
        } else {
            false
        }
    }

    /// Closes any active session and waits up to `timeout` for `handle_session` structured teardown
    /// (video stop, VDD restore, window return) to finish cleanly. Returns `true` when no session
    /// teardown remains in flight.
    pub fn disconnect_and_wait_teardown(&self, timeout: Duration) -> bool {
        let _ = self.disconnect_active();
        let (lock, cvar) = &*self.inner;
        let deadline = Instant::now() + timeout;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        while guard.in_session {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (next_guard, wait_res) = cvar
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
            if wait_res.timed_out() && guard.in_session {
                return false;
            }
        }
        true
    }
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
    pub active_gamepads: Vec<ActiveGamepadSummary>,
    /// True strictly when `VelaSession::is_via_usb_bridge()` confirms live USB bridge provenance.
    pub via_usb_bridge: bool,
    /// True only after `ControlMessage::Hello` + `HelloAck` completed.
    pub hello_completed: bool,
    /// True only after valid post-Hello protocol data was exchanged.
    pub protocol_data_seen: bool,
    /// Coarse transport kind (`"usb_bridge"`, `"direct_udp"`, `"p2p"`, `"none"`).
    pub transport_kind: String,
    /// Verified path classification (`"usb_bridge"`, `"lan_direct"`, `"wan_direct"`, `"relay"`, `"unknown"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_kind: Option<String>,
    /// Active video transport mode (`"stream_per_frame"` or `"vela_rtc"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_mode: Option<String>,
    /// Observed packet loss rate in permille (`0..=1000`); `None` when unmeasured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loss_permille: Option<u32>,
    /// Observed actual send bitrate in kbps; `None` when unmeasured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_send_kbps: Option<u32>,
    /// Concise adaptation reason token (e.g. `"healthy"`, `"roam_reset"`, `"congestion_bitrate"`, `"congestion_resolution"`, `"recovery"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adaptation_reason: Option<String>,
    /// Active encoder output width (may be downscaled below physical/VDD mode during congestion).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encode_width: Option<u16>,
    /// Active encoder output height (may be downscaled below physical/VDD mode during congestion).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encode_height: Option<u16>,
}

fn transport_mode_wire(mode: VideoTransportMode) -> &'static str {
    match mode {
        VideoTransportMode::StreamPerFrame => "stream_per_frame",
        VideoTransportMode::VelaRtc => "vela_rtc",
    }
}

/// Bounded encoded-frame channel capacity between the Windows capture thread and transport pump.
/// Kept compact (`3` frames) so capture cannot stack 133–266ms ahead of transport under congestion.
pub const VIDEO_FRAME_CHANNEL_CAPACITY: usize = 3;
/// Minimum target bitrate (`6_000 kbps`) required before `EncodeResolutionLadder` upscales back
/// toward base resolution (prevents upscaling back to 2240p on a 2–3 Mbps cellular WAN link).
pub const RESOLUTION_UPSCALE_MIN_BITRATE_KBPS: u32 = 6_000;
/// Minimum server-side deduplication cooldown (`400ms`) for client `RequestKeyframe` bursts.
pub const KEYFRAME_REQUEST_MIN_COOLDOWN_MS: u64 = 400;

/// Returns the active wire audio bitrate in kbps (`128` for unified Opus, `1650` for PCM16
/// fallback, `0` when muted/disabled), ready to forward into `VelaSession::set_audio_bitrate_kbps`.
pub fn active_audio_bitrate_kbps(audio_enabled: bool, codec: AudioCodec) -> u32 {
    if !audio_enabled {
        0
    } else {
        match codec {
            AudioCodec::Opus => crate::audio::OPUS_ACTIVE_BITRATE_KBPS,
            AudioCodec::Pcm16 => crate::audio::PCM16_ACTIVE_BITRATE_KBPS,
        }
    }
}

/// Atomically reconciles the live session audio bitrate accounting on a LAN/USB <-> WAN path roam.
/// All paths (LAN, USB, and WAN) use unified `128 kbps` `RestrictedLowDelay` Opus; when audio is
/// muted (`0`), preserves `0` without racing against concurrent mute transitions.
pub(crate) fn sync_session_audio_bitrate_on_path_change(
    session: &VelaSession,
    active_audio_kbps: &AtomicU32,
    _is_wan: bool,
) -> u32 {
    let next_kbps = active_audio_bitrate_kbps(true, AudioCodec::Opus);
    let mut cur = active_audio_kbps.load(Ordering::Acquire);
    let applied = loop {
        if cur == 0 {
            break 0;
        }
        match active_audio_kbps.compare_exchange_weak(
            cur,
            next_kbps,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => break next_kbps,
            Err(observed) => cur = observed,
        }
    };
    session.set_audio_bitrate_kbps(applied);
    applied
}

/// Computes the server-side `RequestKeyframe` deduplication cooldown: `max(400ms, 2 * rtt)`.
pub(crate) fn compute_keyframe_request_cooldown(rtt: Duration) -> Duration {
    Duration::from_millis(KEYFRAME_REQUEST_MIN_COOLDOWN_MS).max(rtt.saturating_mul(2))
}

/// Minimum cooldown between transport-congestion-triggered IDR requests in `video_pump`
/// (`1.5s`), preventing sustained congestion from sparking back-to-back IDR storms while
/// preserving clean recovery once the path drains.
pub(crate) const VIDEO_PUMP_CONGESTION_KEYFRAME_COOLDOWN_MS: u64 = 1_500;

/// Computes the `video_pump` congestion keyframe cooldown: `max(1500ms, 2 * rtt)`.
pub(crate) fn compute_congestion_keyframe_cooldown(rtt: Duration) -> Duration {
    Duration::from_millis(VIDEO_PUMP_CONGESTION_KEYFRAME_COOLDOWN_MS).max(rtt.saturating_mul(2))
}

/// Server-side `RequestKeyframe` deduplicator enforcing `max(400ms, 2 * rtt)` between
/// client-initiated IDR requests (and `max(1500ms, 2 * rtt)` for `video_pump` congestion
/// recovery) so bursts cannot trigger IDR storms.
#[derive(Debug, Default)]
pub(crate) struct KeyframeRequestDedup {
    last_accepted_at: Option<Instant>,
}

impl KeyframeRequestDedup {
    pub(crate) fn new() -> Self {
        Self {
            last_accepted_at: None,
        }
    }

    fn should_accept_with_cooldown(&mut self, now: Instant, cooldown: Duration) -> bool {
        if let Some(prev) = self.last_accepted_at
            && now.saturating_duration_since(prev) < cooldown
        {
            return false;
        }
        self.last_accepted_at = Some(now);
        true
    }

    pub(crate) fn should_accept(&mut self, now: Instant, rtt: Duration) -> bool {
        self.should_accept_with_cooldown(now, compute_keyframe_request_cooldown(rtt))
    }

    pub(crate) fn should_accept_congestion(&mut self, now: Instant, rtt: Duration) -> bool {
        self.should_accept_with_cooldown(now, compute_congestion_keyframe_cooldown(rtt))
    }

    pub(crate) fn reset(&mut self) {
        self.last_accepted_at = None;
    }
}

/// Evaluates whether the encoder resolution ladder should count the current tick as genuinely
/// congested (requiring real loss `>= 3%` or GCC `Overusing` — never mere elevated WAN RTT).
pub(crate) fn is_resolution_ladder_congested(
    is_paused: bool,
    loss_permille: Option<u32>,
    congestion_events_delta: u64,
    bandwidth_usage: vela_transport::rtc::BandwidthUsage,
) -> bool {
    if is_paused {
        return false;
    }
    loss_permille.is_some_and(|l| l >= 30)
        || bandwidth_usage == vela_transport::rtc::BandwidthUsage::Overusing
        || (congestion_events_delta >= 3 && loss_permille.is_some_and(|l| l >= 20))
}

/// Evaluates whether `EncodeResolutionLadder` may upscale back toward base resolution: requires
/// `target_bitrate_kbps >= 6_000` in addition to low loss (`<= 0.5%`), zero congestion events,
/// non-Overusing GCC state, and `0 < rtt_ms < 100`.
pub(crate) fn is_resolution_ladder_healthy_for_upscale(
    is_paused: bool,
    loss_permille: Option<u32>,
    congestion_events_delta: u64,
    bandwidth_usage: vela_transport::rtc::BandwidthUsage,
    rtt_ms: u32,
    target_bitrate_kbps: u32,
) -> bool {
    !is_paused
        && target_bitrate_kbps >= RESOLUTION_UPSCALE_MIN_BITRATE_KBPS
        && loss_permille.is_none_or(|l| l <= 5)
        && congestion_events_delta == 0
        && bandwidth_usage != vela_transport::rtc::BandwidthUsage::Overusing
        && rtt_ms > 0
        && rtt_ms < 100
}

/// Returns a non-intrusive diagnostic notice when capturing a physical display whose current
/// Windows mode refresh rate is `<= 30Hz` (e.g. `4K@30Hz`), which physically caps DXGI capture
/// at 30fps regardless of ABR/network headroom.
pub(crate) fn physical_low_refresh_warning(
    monitors: &[MonitorDescriptor],
    target_device: Option<&str>,
    is_virtual: bool,
) -> Option<String> {
    if is_virtual {
        return None;
    }
    let mon = target_device
        .and_then(|dev| {
            monitors
                .iter()
                .find(|m| !m.is_virtual && m.device_name.eq_ignore_ascii_case(dev))
        })
        .or_else(|| monitors.iter().find(|m| !m.is_virtual && m.is_primary))
        .or_else(|| monitors.iter().find(|m| !m.is_virtual))?;
    if mon.refresh_hz == 0 || mon.refresh_hz > 30 {
        return None;
    }
    Some(format!(
        "Physical display '{}' is running at {}x{}@{}Hz (hardware capture capped at {}fps); switch to the 120Hz Virtual Display (VDD) or raise monitor refresh rate to 60Hz+ for smoother gaming",
        mon.device_name, mon.width, mon.height, mon.refresh_hz, mon.refresh_hz
    ))
}

fn coarse_transport_kind_for_identity(id: vela_transport::PathIdentity) -> &'static str {
    if id.is_usb_bridge {
        "usb_bridge"
    } else if id.is_p2p {
        "p2p"
    } else {
        "direct_udp"
    }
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
    fn inject_input_with_policy(&self, event: &InputEvent, _policy: DesktopSwitchPolicy) {
        self.inject_input(event);
    }
    fn inject_winlogon_unlock_text(
        &self,
        text: &str,
        wake_curtain_first: bool,
        press_enter: bool,
        cancel: Arc<AtomicBool>,
    ) {
        let _ = crate::input::dispatch_winlogon_unlock_text_cancellable(
            text,
            wake_curtain_first,
            press_enter,
            cancel,
        );
    }
    fn inject_fast_input(&self, pkt: &FastInputPacket);
    fn inject_fast_input_with_policy(&self, pkt: &FastInputPacket, _policy: DesktopSwitchPolicy) {
        self.inject_fast_input(pkt);
    }
    /// Toggles v0.8.3+ logical-point `PointerDelta` DPI scaling (`true` ONLY when peer negotiated
    /// `ProtocolExtensionCapabilities { supports_display_geometry_v2: true }`).
    fn set_logical_delta_mode(&self, _enabled: bool) {}
    /// Releases all held remote keyboard keys, mouse buttons, synthetic pen contact/range, and
    /// zeroes all connected virtual gamepad slots to neutral without unplugging them.
    fn release_all_keys(&self) {}
    /// Switches between Mac/Android adaptive chord translation (`false`) and native Windows
    /// keyboard passthrough (`true`, used when a Windows Desktop Viewer connects).
    fn set_windows_native_keys(&self, _enabled: bool) {}
    fn switch_space(&self, direction: i8);
    fn pinch_zoom(&self, scale_delta: f32, x_norm: f32, y_norm: f32);
    fn list_windows(&self) -> Vec<WindowInfo>;
    fn foreground_window_id(&self) -> Option<u32> {
        None
    }
    fn pull_window(&self, window_id: u32);
    fn should_auto_follow_window(&self, window_id: u32) -> bool {
        should_auto_follow_hwnd(window_id)
    }
    fn return_window(&self, window_id: u32);
    fn return_all_windows(&self);
    /// Evacuates any remaining visible top-level user windows still on the virtual display
    /// (e.g. user-dragged or newly created windows) safely onto the primary physical work area
    /// before restoring or detaching the virtual display.
    fn evacuate_virtual_display_windows(&self) -> usize {
        0
    }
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
    ) -> Option<StartedVideoSession> {
        None
    }
    fn start_video_session_with_events(
        &self,
        req: VideoSessionRequest,
        video_tx: mpsc::Sender<EncodedVideoFrame>,
        _target_event_tx: Option<mpsc::UnboundedSender<CaptureTargetEvent>>,
    ) -> Option<StartedVideoSession> {
        self.start_video_session(req, video_tx)
    }
    fn start_audio_stream(&self, _tx: crate::audio::AudioRingSender, _frame_10ms: Arc<AtomicBool>) {
    }
    fn stop_audio_stream(&self) {}
    fn start_cursor_tracker(&self, _tx: mpsc::Sender<(CursorUpdateHeader, Bytes)>) {}
    fn stop_cursor_tracker(&self) {}
    /// Echoes the authoritative OS cursor coordinate with `input_seq` when a `FastInput` pointer
    /// event is suppressed (e.g. genuine physical HID `RequireBorrow`) so clients reconcile
    /// immediately instead of waiting on a blind fallback timeout.
    fn echo_suppressed_cursor_seq(&self, _input_seq: u16) {}

    // --- T2 Dynamic Virtual Display & v0.6 Target Switching ---
    fn prefers_virtual_display(&self) -> bool {
        true
    }
    fn virtual_display_as_primary(&self) -> bool {
        false
    }
    fn virtual_display_supported(&self) -> bool {
        self.display_status().has_virtual_display
    }
    fn enumerate_displays(&self) -> Vec<MonitorDescriptor> {
        let disp = self.display_status();
        vec![MonitorDescriptor {
            device_name: self.active_display_device_name().unwrap_or_default(),
            adapter_string: disp.active_monitor_name,
            is_primary: !disp.has_virtual_display,
            is_virtual: disp.has_virtual_display,
            left: 0,
            top: 0,
            width: disp.width,
            height: disp.height,
            scale: disp.scale,
            refresh_hz: 60,
        }]
    }
    fn bind_session_display_target(&self, _device_name: Option<String>, _is_virtual: bool) {}
    fn clear_session_display_target(&self) {}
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
    fn is_active_display_hdr(&self, _target_device_name: Option<&str>) -> bool {
        false
    }
    /// Reconciles Windows Virtual Display Auto-HDR state for the active virtual display.
    /// Returns `true` strictly when live HDR state actually changed. Never toggles physical displays.
    fn reconcile_virtual_display_hdr(
        &self,
        _client_supports_hdr_pq: bool,
        _requested_color_mode: VideoColorMode,
    ) -> bool {
        false
    }
    fn restore_virtual_display(&self) {}
    /// Restores virtual display mode/DPI without detaching it from Windows display topology.
    /// Used during mid-session display target switches (`virtual -> primary`) and immediate
    /// reconnect handovers so Windows does not violently tear down and re-create the VDD mid-session.
    fn restore_virtual_display_without_detach(&self) {
        self.restore_virtual_display();
    }
    /// Starts a new monotonic VDD lease generation (for hot-reconnect handover).
    fn begin_vdd_lease_generation(&self) -> u64 {
        0
    }
    /// Generation-fenced VDD release so a superseded session never detaches a handed-over VDD.
    fn restore_virtual_display_for_generation(&self, _generation: u64, allow_detach: bool) {
        if allow_detach {
            self.restore_virtual_display();
        } else {
            self.restore_virtual_display_without_detach();
        }
    }
    /// Optional agent-owned [`DesktopCoordinator`] shared with capture/input/cursor subsystems.
    fn desktop_coordinator(&self) -> Option<Arc<DesktopCoordinator>> {
        None
    }
    /// Optional shared read-only [`SharedDisplayGeometry`] store.
    fn shared_display_geometry(&self) -> Option<Arc<SharedDisplayGeometry>> {
        None
    }
    /// Refreshes [`SharedDisplayGeometry`] with live display enumeration and optional active
    /// encoded dimensions `(device_name, enc_w, enc_h)` (used on passive capture dimension changes
    /// so pointer mapping and `DisplayGeometryV2` stay synchronized with the real video stream).
    fn refresh_shared_geometry(
        &self,
        desktop_epoch: u64,
        encoded_override: Option<(&str, u16, u16)>,
    ) {
        if let Some(geom_store) = self.shared_display_geometry() {
            let monitors = self.enumerate_displays();
            let snapshots = crate::display::build_display_geometry_snapshots(
                &monitors,
                desktop_epoch,
                encoded_override,
            );
            let _ = geom_store.refresh_topology(snapshots);
        }
    }
    /// Returns `true` when an explicitly bound target display vanished and input must stop.
    fn is_display_target_missing(&self) -> bool {
        self.shared_display_geometry()
            .is_some_and(|g| g.is_target_missing())
    }
    /// Synchronizes the active desktop epoch to worker queues (e.g. `Win32InputWorker`).
    fn set_desktop_epoch(&self, _epoch: u64) {}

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
    fn capture_display_thumbnails(
        &self,
        _max_width: u16,
        _max_height: u16,
    ) -> Vec<DisplayThumbnailEntry> {
        Vec::new()
    }

    // --- T3 Lock-Screen Monitor & Winlogon GDI Fallback ---
    fn probe_lock_state(&self) -> LockStateSnapshot {
        LockStateSnapshot::default()
    }
    fn start_lock_monitor(&self, _tx: mpsc::Sender<LockStateSnapshot>) {}
    fn stop_lock_monitor(&self) {}
    /// Event-driven wakeup for the lock monitor (e.g. on `WTS_SESSION_UNLOCK`) so interactive
    /// recovery does not wait for the next 350ms poll tick.
    fn wake_lock_monitor(&self) {}
    /// Dismisses Windows 10/11's UWP `LockApp.exe` curtain on `Default` ONLY when `WTS_SESSION_LOCK`
    /// is active and `LockApp.exe` is verified foreground, revealing `WinSta0\Winlogon`.
    fn dismiss_lock_app_curtain_if_needed(&self) -> bool {
        false
    }
    fn capture_lock_screen_frame(&self, _gop_id: u32, _frame_id: u32) -> Option<EncodedStillFrame> {
        None
    }
    /// Strict lock-screen GDI capture returning an explicit error when desktop switching fails
    /// (forbidding capture on the wrong desktop).
    fn capture_lock_screen_frame_checked(
        &self,
        gop_id: u32,
        frame_id: u32,
    ) -> Result<EncodedStillFrame> {
        self.capture_lock_screen_frame(gop_id, frame_id)
            .ok_or_else(|| anyhow::anyhow!("lock-screen still capture unavailable"))
    }
    /// Strict lock-screen GDI capture with optional Win32 cursor compositing (`draw_cursor == true`
    /// when `!client_cursor_enabled`).
    fn capture_lock_screen_frame_with_cursor_checked(
        &self,
        gop_id: u32,
        frame_id: u32,
        _draw_cursor: bool,
    ) -> Result<EncodedStillFrame> {
        self.capture_lock_screen_frame_checked(gop_id, frame_id)
    }

    // --- Wave 2 Adaptive Workspace Profiles & Opt-in Telemetry ---
    fn workspace_profile_store(&self) -> Option<Arc<WorkspaceProfileStore>> {
        None
    }
    fn telemetry(&self) -> Option<Arc<SessionTelemetry>> {
        None
    }

    // --- Wave 3 Bidirectional Virtual Microphone (0x08) ---
    fn client_mic_receiver(&self) -> Option<Arc<ClientMicReceiver>> {
        None
    }

    // --- v0.7 Virtual Gamepad & Rumble (ViGEmBus) ---
    fn gamepad_driver_ready(&self) -> bool {
        false
    }
    fn connect_gamepad(
        &self,
        slot: u8,
        kind: GamepadKind,
        _name: &str,
        _rumble_tx: mpsc::Sender<GamepadRumbleEvent>,
    ) -> GamepadStatusSnapshot {
        GamepadStatusSnapshot {
            slot,
            connected: false,
            driver_ready: self.gamepad_driver_ready(),
            kind,
            message: VIGEMBUS_MISSING_MESSAGE.to_string(),
        }
    }
    fn disconnect_gamepad(&self, slot: u8) -> GamepadStatusSnapshot {
        GamepadStatusSnapshot {
            slot,
            connected: false,
            driver_ready: self.gamepad_driver_ready(),
            kind: GamepadKind::default(),
            message: String::new(),
        }
    }
    fn disconnect_all_gamepads(&self) {}
    fn active_gamepads(&self) -> Vec<ActiveGamepadSummary> {
        Vec::new()
    }

    // --- v0.8 Remote Computer Use: On-Demand Snapshot & Bounded Sparse UIA Tree ---
    fn capture_snapshot(
        &self,
        _request_id: u32,
        _display_id: Option<&str>,
        _window_id: Option<u32>,
        _max_width: u16,
        _format: StillFormat,
    ) -> Result<EncodedStillFrame, (String, String, bool)> {
        Err((
            "NOT_SUPPORTED".into(),
            "on-demand snapshot not implemented on this platform backend".into(),
            false,
        ))
    }
    fn capture_ax_tree(
        &self,
        _display_id: Option<&str>,
        _window_id: Option<u32>,
        _max_depth: u8,
        _max_nodes: u16,
    ) -> Result<crate::ax_tree::WinAxTreeCapture, (String, String, bool)> {
        Err((
            "NOT_SUPPORTED".into(),
            "sparse UIA tree capture not implemented on this platform backend".into(),
            false,
        ))
    }
    fn perform_ax_action(
        &self,
        _token: &str,
        _action: &str,
        _text: Option<&str>,
    ) -> crate::ax_tree::WinAxActionOutcome {
        crate::ax_tree::WinAxActionOutcome {
            ok: false,
            error_code: Some("NOT_SUPPORTED".into()),
            message: "UIA action execution not implemented on this platform backend".into(),
            retryable: false,
        }
    }
    fn inspect_ax_at(&self, _x_norm: f32, _y_norm: f32) -> (String, String, String, Vec<String>) {
        ("Unknown".into(), String::new(), String::new(), Vec::new())
    }
    fn reset_ax_tree_session(&self) {}
    fn start_emergency_stop_monitor(&self, _tx: mpsc::Sender<()>) {}
    fn stop_emergency_stop_monitor(&self) {}

    // --- v0.8 Spatial Window Orchestration & Mobile Live Integration ---
    fn list_display_bounds(&self) -> Vec<DisplayPlacementBounds> {
        let monitors = self.enumerate_displays();
        display_placement_bounds_from_monitors(&monitors, None)
    }
    fn list_window_locations(&self, app_filter: Option<&str>) -> Vec<WindowLocationEntry> {
        let displays = self.list_display_bounds();
        let fg_id = self.foreground_window_id();
        let raw: Vec<RawSpatialWindow> = self
            .list_windows()
            .into_iter()
            .map(|w| RawSpatialWindow {
                window_id: w.window_id,
                pid: u32::try_from(w.pid.max(0)).unwrap_or(0),
                app_name: w.app_name,
                bundle_id: w.bundle_id,
                title: w.title,
                display_id: if w.is_on_virtual_display {
                    "virtual".into()
                } else {
                    "primary".into()
                },
                is_frontmost: fg_id == Some(w.window_id),
                rect: (0, 0, 800, 600),
            })
            .collect();
        let empty_tracker = WindowSpatialTracker::new();
        build_window_location_entries(
            &raw,
            &displays,
            &empty_tracker,
            app_filter,
            std::process::id(),
        )
    }
    fn resolve_window_id_by_app(&self, app_query: &str, prefer_moved_by_vela: bool) -> Option<u32> {
        let entries = self.list_window_locations(None);
        resolve_window_id_in_locations(&entries, app_query, prefer_moved_by_vela)
    }
    fn move_window_to_display(
        &self,
        _window_id: u32,
        _target_display: &str,
        _fit_to_display: bool,
    ) -> std::result::Result<MoveWindowOutcome, (String, String, bool)> {
        Err((
            "NOT_SUPPORTED".into(),
            "cross-display window move is not implemented on this platform backend".into(),
            false,
        ))
    }
    fn moved_window_count(&self) -> usize {
        0
    }
    #[allow(clippy::type_complexity)]
    fn capture_display_jpeg(
        &self,
        _display_id: Option<&str>,
        _max_width: u16,
        _quality: f32,
    ) -> std::result::Result<(u16, u16, Vec<u8>, String), (String, String, bool)> {
        Err((
            "NOT_SUPPORTED".into(),
            "display JPEG capture is not implemented on this platform backend".into(),
            false,
        ))
    }
    fn show_guide_overlay(&self, _annotations: &[GuideAnnotation], _clear: bool) {}
}

/// Bounded SHA-256 deduplicator backed by shared `vela_domain::ClipboardDedupRing`,
/// preventing bidirectional clipboard echo loops across text and image payloads.
pub struct ClipboardDedup {
    text_ring: ClipboardDedupRing,
    image_ring: ClipboardDedupRing,
}

impl Default for ClipboardDedup {
    fn default() -> Self {
        Self {
            text_ring: ClipboardDedupRing::new(16),
            image_ring: ClipboardDedupRing::new(16),
        }
    }
}

fn parse_sha256_hex_32(hex: &str) -> Option<[u8; 32]> {
    let trimmed = hex.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (idx, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&trimmed[idx * 2..idx * 2 + 2], 16).ok()?;
    }
    Some(out)
}

impl ClipboardDedup {
    pub fn record_text(&mut self, text: &str) -> bool {
        self.text_ring.check_and_record(text.as_bytes())
    }

    pub fn record_image(&mut self, content_hash: &str, bytes: &[u8]) -> bool {
        let digest =
            parse_sha256_hex_32(content_hash).unwrap_or_else(|| vela_domain::sha256_bytes(bytes));
        self.image_ring.record_hash(digest)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum AutoFollowTrigger {
    Immediate,
    AfterInputDelay,
}

/// Converts a `LockStateSnapshot` into the wire `ControlMessage::ScreenLockState`
/// (`locked: true` for `PreLogon | Locked`, `locked: false` for `SecurePrompt`).
pub fn lock_snapshot_to_control_message(snap: &LockStateSnapshot) -> ControlMessage {
    let locked = match snap.effective_state() {
        DesktopState::PreLogon | DesktopState::Locked => true,
        DesktopState::SecurePrompt => false,
        _ => snap.locked,
    };
    ControlMessage::ScreenLockState {
        locked,
        screen_sharing_available: snap.service_unlock_available,
        suggested_username: snap.suggested_username.clone(),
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

/// Fast 64-bit FNV-1a content fingerprint over lock-screen still dimensions, format, and payload.
#[inline]
pub fn lock_still_content_fingerprint(still: &EncodedStillFrame) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, b: u8| {
        *h ^= u64::from(b);
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    for b in still.header.width.to_le_bytes() {
        mix(&mut h, b);
    }
    for b in still.header.height.to_le_bytes() {
        mix(&mut h, b);
    }
    mix(&mut h, still.header.format as u8);
    for b in (still.payload.len() as u64).to_le_bytes() {
        mix(&mut h, b);
    }
    for &b in still.payload.as_ref() {
        mix(&mut h, b);
    }
    h
}

/// Returns `true` when Windows 10/11 has locked the session (`WTS_SESSIONSTATE_LOCK`) while
/// `OpenInputDesktop()` is still on `Default` (typically UWP `LockApp.exe` wallpaper curtain),
/// so the `LocalSystem` host should safely dismiss `LockApp.exe` into `WinSta0\Winlogon`.
fn should_auto_dismiss_lock_app_for_snapshot(
    snap: &LockStateSnapshot,
    can_switch_desktop: bool,
) -> bool {
    can_switch_desktop
        && snap.locked
        && crate::lock_screen::is_default_interactive_desktop_name(&snap.desktop_name)
}

/// Pure-Rust change detector and WAN rate/backpressure pacer for [`LockGdiPump`].
///
/// Guarantees a static Winlogon lock screen emits **1** frame (never blasting identical MB-scale
/// stills at 6 FPS), emits immediately whenever pixels change, backs off capture polling when
/// static, and paces consecutive transmissions so QUIC Stream 0 (`Ping`/`Pong` and
/// `UnlockSessionRequest`) is never starved on constrained WAN links.
#[derive(Clone, Debug, Default)]
pub struct LockStillPumpGate {
    last_emitted_fp: Option<u64>,
    unchanged_streak: u32,
}

impl LockStillPumpGate {
    pub const fn new() -> Self {
        Self {
            last_emitted_fp: None,
            unchanged_streak: 0,
        }
    }

    /// Returns `true` strictly for the initial frame or when `fingerprint` differs from the
    /// last transmitted frame.
    #[inline]
    pub fn should_emit(&self, fingerprint: u64) -> bool {
        self.last_emitted_fp != Some(fingerprint)
    }

    /// Records that a frame with `fingerprint` was queued for transmission.
    #[inline]
    pub fn record_emitted(&mut self, fingerprint: u64) {
        self.last_emitted_fp = Some(fingerprint);
        self.unchanged_streak = 0;
    }

    /// Records an unchanged capture tick (advancing idle poll backoff).
    #[inline]
    pub fn record_unchanged(&mut self) {
        self.unchanged_streak = self.unchanged_streak.saturating_add(1);
    }

    /// Computes the next capture poll interval, combining active/idle cadence with WAN
    /// backpressure pacing derived from `last_send_duration`.
    pub fn next_poll_interval(&self, last_send_duration: Duration) -> Duration {
        self.next_poll_interval_for_state(last_send_duration, false)
    }

    /// State-aware variant using [`UAC_GDI_ACTIVE_INTERVAL`] (`100ms`) during active UAC
    /// `DesktopState::SecurePrompt` interaction while preserving `350ms` static idle backoff
    /// and WAN send-time pacing.
    pub fn next_poll_interval_for_state(
        &self,
        last_send_duration: Duration,
        is_secure_prompt: bool,
    ) -> Duration {
        let base = if self.unchanged_streak >= 2 {
            LOCK_GDI_IDLE_POLL_INTERVAL
        } else if is_secure_prompt {
            UAC_GDI_ACTIVE_INTERVAL
        } else {
            LOCK_GDI_FALLBACK_INTERVAL
        };
        if last_send_duration > LOCK_GDI_WAN_PACE_THRESHOLD {
            let paced = last_send_duration
                .saturating_mul(2)
                .min(LOCK_GDI_MAX_PACED_INTERVAL);
            base.max(paced)
        } else {
            base
        }
    }
}

struct ClearInFlightOnDrop(Arc<AtomicBool>);

impl Drop for ClearInFlightOnDrop {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Event-paced, change-deduplicated OS-thread GDI pump for `WinSta0\Winlogon` lock-screen
/// and UAC `SecurePrompt` streaming with strict single-frame in-flight backpressure,
/// input-driven wakeup, and `<1ms` Condvar teardown.
struct LockGdiPump {
    stop_signal: Arc<(Mutex<bool>, Condvar)>,
    force_refresh: Arc<AtomicBool>,
    input_wake: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    pump_task: Option<tokio::task::JoinHandle<()>>,
}

impl LockGdiPump {
    #[allow(clippy::too_many_arguments)]
    fn start(
        session: Arc<VelaSession>,
        platform: Arc<dyn HostPlatform>,
        latest_video_ids: Arc<AtomicU64>,
        video_paused_flag: Arc<AtomicBool>,
        client_cursor_flag: Arc<AtomicBool>,
        desktop_coordinator: Arc<DesktopCoordinator>,
        lock_still_unfrozen_tx: mpsc::Sender<u64>,
        capture_epoch: u64,
    ) -> Self {
        let stop_signal = Arc::new((Mutex::new(false), Condvar::new()));
        let stop_bg = Arc::clone(&stop_signal);
        let force_refresh = Arc::new(AtomicBool::new(false));
        let force_refresh_bg = Arc::clone(&force_refresh);
        let input_wake = Arc::new(AtomicBool::new(false));
        let input_wake_bg = Arc::clone(&input_wake);
        let in_flight = Arc::new(AtomicBool::new(false));
        let in_flight_bg = Arc::clone(&in_flight);
        let last_send_ms = Arc::new(AtomicU64::new(0));
        let last_send_ms_bg = Arc::clone(&last_send_ms);
        let (tx, mut rx) = mpsc::channel::<EncodedStillFrame>(1);
        let coord_send = Arc::clone(&desktop_coordinator);

        let pump_task = tokio::spawn(async move {
            while let Some(still) = rx.recv().await {
                let _clear_guard = ClearInFlightOnDrop(Arc::clone(&in_flight));
                // Second pre-send epoch verification: discard stale-epoch lock frames immediately.
                if !coord_send.can_publish_lock_still(capture_epoch) {
                    continue;
                }
                let send_start = Instant::now();
                if session
                    .send_still_frame(still.header, still.payload)
                    .await
                    .is_err()
                {
                    break;
                }
                let elapsed_ms = send_start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                last_send_ms.store(elapsed_ms, Ordering::Relaxed);
                if coord_send.mark_lock_still_delivered(capture_epoch) {
                    let _ = lock_still_unfrozen_tx.try_send(capture_epoch);
                }
            }
        });

        let thread = std::thread::Builder::new()
            .name("vela-win-lock-gdi".to_string())
            .spawn(move || {
                let mut gdi_seq: u32 = 0;
                let mut gate = LockStillPumpGate::new();
                loop {
                    let (lock, cvar) = &*stop_bg;
                    if lock.lock().map(|g| *g).unwrap_or(true) || tx.is_closed() {
                        break;
                    }
                    let tick_start = std::time::Instant::now();
                    if input_wake_bg.swap(false, Ordering::AcqRel) {
                        gate.unchanged_streak = 0;
                    }
                    if !video_paused_flag.load(Ordering::Relaxed)
                        && !in_flight_bg.load(Ordering::Acquire)
                        && desktop_coordinator.can_publish_lock_still(capture_epoch)
                    {
                        let (last_gop, last_frame) =
                            unpack_video_ids(latest_video_ids.load(Ordering::Relaxed));
                        let gop_id = last_gop.max(1);
                        let next_seq = gdi_seq.wrapping_add(1).max(1);
                        let frame_id = last_frame.saturating_add(next_seq);
                        let draw_cursor = !client_cursor_flag.load(Ordering::Acquire);
                        match platform.capture_lock_screen_frame_with_cursor_checked(
                            gop_id,
                            frame_id,
                            draw_cursor,
                        ) {
                            Ok(frame) => {
                                let fp = lock_still_content_fingerprint(&frame);
                                let forced = force_refresh_bg.load(Ordering::Acquire);
                                if !forced && !gate.should_emit(fp) {
                                    gate.record_unchanged();
                                } else if desktop_coordinator.can_publish_lock_still(capture_epoch)
                                {
                                    in_flight_bg.store(true, Ordering::Release);
                                    if tx.try_send(frame).is_ok() {
                                        if forced {
                                            force_refresh_bg.store(false, Ordering::Release);
                                        }
                                        gdi_seq = next_seq;
                                        gate.record_emitted(fp);
                                    } else {
                                        in_flight_bg.store(false, Ordering::Release);
                                    }
                                }
                            }
                            Err(err) => {
                                tracing::debug!(
                                    "LockGdiPump skipped frame on switch/capture error: {err:#}"
                                );
                            }
                        }
                    }

                    let is_secure_prompt =
                        desktop_coordinator.state() == DesktopState::SecurePrompt;
                    let target_interval = gate.next_poll_interval_for_state(
                        Duration::from_millis(last_send_ms_bg.load(Ordering::Relaxed)),
                        is_secure_prompt,
                    );
                    let remain = target_interval.saturating_sub(tick_start.elapsed());
                    if !remain.is_zero() {
                        let Ok(st) = lock.lock() else {
                            break;
                        };
                        if *st || tx.is_closed() {
                            break;
                        }
                        if (force_refresh_bg.load(Ordering::Acquire)
                            || input_wake_bg.load(Ordering::Acquire))
                            && !in_flight_bg.load(Ordering::Acquire)
                            && !video_paused_flag.load(Ordering::Relaxed)
                        {
                            continue;
                        }
                        let _ = cvar.wait_timeout(st, remain);
                    }
                }
            })
            .ok();

        Self {
            stop_signal,
            force_refresh,
            input_wake,
            thread,
            pump_task: Some(pump_task),
        }
    }

    /// Bypasses static-frame deduplication once and immediately wakes the pump thread to emit
    /// a fresh lock-screen still (used on `RequestKeyframe` and `VideoStreamControl { paused: false }`).
    fn force_refresh(&self) {
        self.force_refresh.store(true, Ordering::Release);
        let (lock, cvar) = &*self.stop_signal;
        if let Ok(_guard) = lock.lock() {
            cvar.notify_all();
        }
    }

    /// Wakes the pump thread immediately after UAC/Winlogon input (hover/click/key) so UI
    /// feedback renders crisply while still suppressing unchanged static frames via dedup.
    fn notify_input(&self) {
        self.input_wake.store(true, Ordering::Release);
        let (lock, cvar) = &*self.stop_signal;
        if let Ok(_guard) = lock.lock() {
            cvar.notify_all();
        }
    }

    async fn stop_async(mut self) {
        let (lock, cvar) = &*self.stop_signal;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            cvar.notify_all();
        }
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
        let (lock, cvar) = &*self.stop_signal;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            cvar.notify_all();
        }
        if let Some(task) = self.pump_task.take() {
            task.abort();
        }
    }
}

/// Returns `true` when the client's advertised `color_transfer` explicitly supports HDR10
/// SMPTE ST.2084 PQ presentation (`"pq"`, `"st2084"`, or `"smpte2084"`, case-insensitive).
pub(crate) fn client_color_transfer_supports_hdr_pq(color_transfer: Option<&str>) -> bool {
    color_transfer.is_some_and(|t| {
        let norm = t.trim().to_ascii_lowercase();
        matches!(norm.as_str(), "pq" | "st2084" | "smpte2084")
    })
}

/// Gates requested [`VideoColorMode`] against client 10-bit HEVC and HDR10 PQ transfer
/// capabilities so non-10-bit clients never receive Main10 P010 streams, and non-HDR clients
/// (`!client_supports_hdr_pq`) NEVER receive `Hdr10Bit420PqBt2020` on an HDR desktop (resolving
/// cleanly to `Sdr8Bit420Bt709` with GPU tone mapping while `wants_fp16_surface_capture` stays
/// `true` because `desktop_is_hdr == true`).
fn effective_video_color_mode(
    requested: VideoColorMode,
    client_supports_hevc_10bit: Option<bool>,
    client_supports_hdr_pq: bool,
    desktop_is_hdr: bool,
) -> VideoColorMode {
    if client_supports_hevc_10bit == Some(false) {
        return match requested {
            VideoColorMode::Auto | VideoColorMode::Hdr10Bit420 => VideoColorMode::Sdr8Bit420,
            VideoColorMode::Sdr8Bit420 | VideoColorMode::Chroma444 => requested,
        };
    }
    if !client_supports_hdr_pq {
        return match requested {
            VideoColorMode::Auto => VideoColorMode::Sdr8Bit420,
            VideoColorMode::Hdr10Bit420 if desktop_is_hdr => VideoColorMode::Sdr8Bit420,
            VideoColorMode::Hdr10Bit420
            | VideoColorMode::Sdr8Bit420
            | VideoColorMode::Chroma444 => requested,
        };
    }
    requested
}

/// Returns whether the current session codec, client capabilities, and requested color mode can
/// actually transport an HDR10 PQ stream — gating Virtual Display Auto-HDR so H.264, non-10-bit,
/// `Sdr8Bit420`, and `Chroma444` sessions never needlessly flip Windows HDR on the VDD.
fn session_eligible_for_virtual_display_hdr(
    codec: VideoCodec,
    client_supports_hevc_10bit: Option<bool>,
    client_supports_hdr_pq: bool,
    requested_color_mode: VideoColorMode,
) -> bool {
    client_supports_hdr_pq
        && codec == VideoCodec::Hevc
        && client_supports_hevc_10bit != Some(false)
        && !matches!(
            requested_color_mode,
            VideoColorMode::Sdr8Bit420 | VideoColorMode::Chroma444
        )
}

/// Maps a resolved [`CaptureColorProfile`] to honest `DisplayChanged` color space metadata so
/// Android SurfaceFlinger / MediaCodec switches between BT.2020 PQ HDR10 and BT.709 SDR accurately.
fn display_color_metadata_for_profile(
    profile: CaptureColorProfile,
) -> (Option<String>, Option<String>) {
    if profile.is_hdr_pq() {
        (Some("bt2020".to_string()), Some("pq".to_string()))
    } else {
        (Some("bt709".to_string()), Some("sdr".to_string()))
    }
}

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

fn resolve_physical_target_geometry(
    target: &str,
    monitors: &[MonitorDescriptor],
    fallback_disp: &DisplayModeStatus,
) -> (u16, u16, u8, Orientation, Option<String>, String) {
    let resolved = resolve_display_target(target, monitors);
    let (mon_w, mon_h, scale, dev, active_id) = match resolved.monitor {
        Some(ref m) if !resolved.is_virtual => (
            m.width,
            m.height,
            m.scale.clamp(1, 3),
            (!m.device_name.trim().is_empty()).then(|| m.device_name.clone()),
            resolved.active_display_id,
        ),
        _ => (
            fallback_disp.width,
            fallback_disp.height,
            fallback_disp.scale.clamp(1, 3),
            None,
            "primary".to_string(),
        ),
    };
    // Capture physical monitors at their native resolution (rounded to even, capped safely at 4K)
    // without ever mutating physical DEVMODEW or DPI scale.
    let (enc_w, enc_h) = compute_encode_dimensions(mon_w, mon_h, mon_w, mon_h);
    let orientation = if enc_w >= enc_h {
        Orientation::Landscape
    } else {
        Orientation::Portrait
    };
    (enc_w, enc_h, scale, orientation, dev, active_id)
}

#[allow(clippy::too_many_arguments)]
fn build_session_displays_update(
    platform: &Arc<dyn HostPlatform>,
    active_display_id: &str,
    active_is_virtual: bool,
    req_w: u16,
    req_h: u16,
    req_scale: u8,
    req_orientation: Orientation,
    enc_w: u16,
    enc_h: u16,
    enc_scale: u8,
) -> ControlMessage {
    let monitors = platform.enumerate_displays();
    let virtual_supported = platform.virtual_display_supported()
        || active_is_virtual
        || monitors.iter().any(|m| m.is_virtual);
    let virtual_hint = if active_is_virtual {
        Some((enc_w, enc_h, enc_scale))
    } else if req_w > 0 && req_h > 0 {
        let (nw, nh) = normalize_target_dimensions(req_w, req_h, req_orientation);
        Some((nw, nh, req_scale.clamp(1, 3)))
    } else {
        None
    };
    let displays =
        build_host_display_list_with_virtual_hint(&monitors, virtual_supported, virtual_hint);
    let resolved_active_id = if displays.iter().any(|d| d.id == active_display_id) {
        active_display_id.to_string()
    } else {
        displays
            .first()
            .map(|d| d.id.clone())
            .unwrap_or_else(|| "primary".to_string())
    };
    ControlMessage::HostDisplaysUpdate {
        displays,
        active_display_id: resolved_active_id,
        virtual_supported,
    }
}

/// Enforces the hard Primary-only `(0, 0)` display invariant whenever `!state.is_interactive()`
/// (`PreLogon | Locked | SecurePrompt | Transitioning | AccessDenied`):
/// - Never creates or configures a virtual display.
/// - Binds session target & `SharedDisplayGeometry` strictly to the Primary physical monitor at `(0, 0)`.
/// - Advertises `HostDisplaysUpdate { displays: [primary_only], active_display_id: "primary", virtual_supported: false }`.
fn bind_non_interactive_primary_display(
    platform: &Arc<dyn HostPlatform>,
    desktop_epoch: u64,
) -> (u16, u16, u8, Orientation, Option<String>, ControlMessage) {
    let monitors = platform.enumerate_displays();
    let disp = platform.display_status();
    let mut primary_mon = monitors
        .iter()
        .find(|m| !m.is_virtual && m.is_primary)
        .or_else(|| monitors.iter().find(|m| !m.is_virtual))
        .cloned()
        .unwrap_or_else(|| MonitorDescriptor {
            device_name: String::new(),
            adapter_string: disp.active_monitor_name.clone(),
            is_primary: true,
            is_virtual: false,
            left: 0,
            top: 0,
            width: disp.width.max(2),
            height: disp.height.max(2),
            scale: disp.scale.clamp(1, 3),
            refresh_hz: 60,
        });
    primary_mon.is_primary = true;
    primary_mon.is_virtual = false;
    primary_mon.left = 0;
    primary_mon.top = 0;
    let (enc_w, enc_h) = compute_encode_dimensions(
        primary_mon.width,
        primary_mon.height,
        primary_mon.width,
        primary_mon.height,
    );
    let scale = primary_mon.scale.clamp(1, 3);
    let orientation = if enc_w >= enc_h {
        Orientation::Landscape
    } else {
        Orientation::Portrait
    };
    let dev_opt =
        (!primary_mon.device_name.trim().is_empty()).then(|| primary_mon.device_name.clone());
    platform.bind_session_display_target(dev_opt.clone(), false);
    if let Some(geom_store) = platform.shared_display_geometry() {
        let snaps = crate::display::build_display_geometry_snapshots(
            std::slice::from_ref(&primary_mon),
            desktop_epoch,
            dev_opt.as_deref().map(|dev| (dev, enc_w, enc_h)),
        );
        let _ = geom_store.bind_and_refresh(snaps, None, dev_opt.as_deref());
    }
    let displays =
        build_host_display_list_with_virtual_hint(std::slice::from_ref(&primary_mon), false, None);
    let displays_msg = ControlMessage::HostDisplaysUpdate {
        displays,
        active_display_id: "primary".to_string(),
        virtual_supported: false,
    };
    (enc_w, enc_h, scale, orientation, dev_opt, displays_msg)
}

fn restart_cursor_pump(
    cursor_pump_task: &mut Option<tokio::task::JoinHandle<()>>,
    platform: &Arc<dyn HostPlatform>,
    session: &Arc<VelaSession>,
    desktop_coordinator: &Arc<DesktopCoordinator>,
) {
    platform.stop_cursor_tracker();
    if let Some(task) = cursor_pump_task.take() {
        task.abort();
    }
    let (c_tx, mut c_rx) = mpsc::channel::<(CursorUpdateHeader, Bytes)>(32);
    platform.start_cursor_tracker(c_tx);
    let sess_c = Arc::clone(session);
    let coord_c = Arc::clone(desktop_coordinator);
    *cursor_pump_task = Some(tokio::spawn(async move {
        while let Some((hdr, png)) = c_rx.recv().await {
            let epoch = coord_c.epoch();
            if !coord_c.can_publish_cursor(epoch) {
                continue;
            }
            if sess_c.send_cursor_update(hdr, png).await.is_err() {
                break;
            }
        }
    }));
}

fn stop_cursor_pump(
    cursor_pump_task: &mut Option<tokio::task::JoinHandle<()>>,
    platform: &Arc<dyn HostPlatform>,
) {
    platform.stop_cursor_tracker();
    if let Some(task) = cursor_pump_task.take() {
        task.abort();
    }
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
            send_app_icons_or_offload(session, icons).await?;
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ActiveCaptureSignature {
    width: u16,
    height: u16,
    fps: u8,
    codec: VideoCodec,
    color_mode: VideoColorMode,
    color_profile: CaptureColorProfile,
    hide_cursor: bool,
    target_device_name: Option<String>,
}

impl ActiveCaptureSignature {
    fn from_request(req: &VideoSessionRequest, color_profile: CaptureColorProfile) -> Self {
        Self {
            width: req.width,
            height: req.height,
            fps: req.fps,
            codec: req.codec,
            color_mode: req.color_mode,
            color_profile,
            hide_cursor: req.hide_cursor,
            target_device_name: req.target_device_name.clone(),
        }
    }
}

#[derive(Default)]
struct ThumbnailFlightState {
    in_flight: Option<(u16, u16)>,
    pending_latest: Option<(u16, u16)>,
}

struct ClearThumbnailFlightOnDrop {
    state: Arc<Mutex<ThumbnailFlightState>>,
}

impl Drop for ClearThumbnailFlightOnDrop {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.in_flight = None;
            guard.pending_latest = None;
        }
    }
}

/// Per-session single-flight coalescer for heavy GDI / PrintWindow thumbnail requests.
///
/// Ensures at most ONE capture task runs per thumbnail class at any instant, collapses duplicate
/// in-flight requests with identical dimensions, and coalesces overlapping bursts with differing
/// dimensions into a single trailing capture using the latest requested dimensions.
#[derive(Clone, Default)]
struct ThumbnailSingleFlight {
    state: Arc<Mutex<ThumbnailFlightState>>,
    task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

impl ThumbnailSingleFlight {
    fn new() -> Self {
        Self::default()
    }

    fn request<F, Fut>(&self, max_width: u16, max_height: u16, runner: F)
    where
        F: Fn(u16, u16) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(active_dims) = guard.in_flight {
                if active_dims != (max_width, max_height) || guard.pending_latest.is_some() {
                    guard.pending_latest = Some((max_width, max_height));
                }
                return;
            }
            guard.in_flight = Some((max_width, max_height));
            guard.pending_latest = None;
        }

        let state_bg = Arc::clone(&self.state);
        let handle = tokio::spawn(async move {
            let _clear_guard = ClearThumbnailFlightOnDrop {
                state: Arc::clone(&state_bg),
            };
            let mut cur = (max_width, max_height);
            loop {
                runner(cur.0, cur.1).await;
                let next = {
                    let mut guard = state_bg.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(pending) = guard.pending_latest.take() {
                        guard.in_flight = Some(pending);
                        Some(pending)
                    } else {
                        guard.in_flight = None;
                        None
                    }
                };
                match next {
                    Some(dims) => cur = dims,
                    None => break,
                }
            }
        });
        if let Ok(mut slot) = self.task.lock() {
            *slot = Some(handle);
        }
    }

    fn abort(&self) {
        if let Ok(mut slot) = self.task.lock()
            && let Some(handle) = slot.take()
        {
            handle.abort();
        }
        if let Ok(mut guard) = self.state.lock() {
            guard.in_flight = None;
            guard.pending_latest = None;
        }
    }
}

struct ActiveVideoHandles {
    started: Option<StartedVideoSession>,
    active_sig: Option<ActiveCaptureSignature>,
    video_pump: Option<tokio::task::JoinHandle<()>>,
    shared_ctrl: Arc<Mutex<Option<Arc<CaptureControl>>>>,
    latest_video_ids: Arc<AtomicU64>,
    video_paused_flag: Arc<AtomicBool>,
    display_scale: Arc<AtomicU8>,
    desktop_coordinator: Arc<DesktopCoordinator>,
    keyframe_unfrozen_tx: mpsc::Sender<u64>,
    peer_ext_caps: Arc<Mutex<(u16, bool, bool)>>,
    is_wan_flag: Arc<AtomicBool>,
}

impl ActiveVideoHandles {
    fn new(
        video_paused_flag: Arc<AtomicBool>,
        desktop_coordinator: Arc<DesktopCoordinator>,
        keyframe_unfrozen_tx: mpsc::Sender<u64>,
        peer_ext_caps: Arc<Mutex<(u16, bool, bool)>>,
        is_wan_flag: Arc<AtomicBool>,
    ) -> Self {
        Self {
            started: None,
            active_sig: None,
            video_pump: None,
            shared_ctrl: Arc::new(Mutex::new(None)),
            latest_video_ids: Arc::new(AtomicU64::new(0)),
            video_paused_flag,
            display_scale: Arc::new(AtomicU8::new(1)),
            desktop_coordinator,
            keyframe_unfrozen_tx,
            peer_ext_caps,
            is_wan_flag,
        }
    }

    fn set_display_scale(&self, scale: u8) {
        self.display_scale
            .store(scale.clamp(1, 3), Ordering::Release);
    }

    fn sync_live_control(&mut self, fps: u8, hide_cursor: bool) {
        if let Some(sig) = self.active_sig.as_mut() {
            sig.fps = fps;
            sig.hide_cursor = hide_cursor;
        }
    }

    async fn stop(&mut self) {
        self.active_sig = None;
        if let Ok(mut guard) = self.shared_ctrl.lock() {
            *guard = None;
        }
        if let Some(task) = self.video_pump.take() {
            task.abort();
        }
        if let Some(prev) = self.started.take() {
            prev.control.stop();
            let join_task = tokio::task::spawn_blocking(move || prev.stop_and_join());
            if tokio::time::timeout(CAPTURE_STOP_JOIN_TIMEOUT, join_task)
                .await
                .is_err()
            {
                warn!(
                    "Capture worker teardown exceeded {}ms; detaching stop wait to keep session control loop responsive",
                    CAPTURE_STOP_JOIN_TIMEOUT.as_millis()
                );
            }
        }
    }

    async fn restart(
        &mut self,
        ctx: &VideoRestartContext<'_>,
        req: VideoSessionRequest,
        display_scale: u8,
        color_profile: CaptureColorProfile,
        policy: RestartPolicy,
    ) {
        let sig = ActiveCaptureSignature::from_request(&req, color_profile);
        if matches!(policy, RestartPolicy::IfChanged)
            && self.started.is_some()
            && self.active_sig.as_ref() == Some(&sig)
        {
            return;
        }
        self.stop().await;
        self.set_display_scale(display_scale);
        let (base_gop, base_frame) =
            unpack_video_ids(self.latest_video_ids.load(Ordering::Acquire));
        let mut last_sent_dims = (req.width, req.height);
        let (color_primaries_v, color_transfer_v) =
            display_color_metadata_for_profile(color_profile);

        let (v_tx, mut v_rx) = mpsc::channel::<EncodedVideoFrame>(VIDEO_FRAME_CHANNEL_CAPACITY);
        let is_wan = self.is_wan_flag.load(Ordering::Acquire);
        crate::capture::set_session_wan_hint(is_wan);
        let target_dev_v = req.target_device_name.clone();
        info!(
            "Restarting capture pipeline: {}x{} @ {}fps {}kbps codec={:?} color={:?} hide_cursor={} wan={} target={:?}",
            req.width,
            req.height,
            req.fps,
            req.bitrate_kbps,
            req.codec,
            req.color_mode,
            req.hide_cursor,
            is_wan,
            req.target_device_name
        );
        if let Some(started) = ctx.platform.start_video_session_with_events(
            req,
            v_tx,
            Some(ctx.capture_target_tx.clone()),
        ) {
            started.control.set_is_wan(is_wan);
            {
                let sess_pacer = Arc::clone(ctx.session);
                started
                    .control
                    .set_pacer_queue_delay_provider(Arc::new(move || {
                        u64::from(sess_pacer.rtc_pacer_queue_delay_ms())
                    }));
            }
            if self.desktop_coordinator.awaiting_interactive_keyframe() {
                started.control.request_keyframe();
            }
            if let Ok(mut guard) = self.shared_ctrl.lock() {
                *guard = Some(Arc::clone(&started.control));
            }
            let telemetry = ctx.telemetry.clone();
            let latest_abr = Arc::clone(ctx.latest_abr);
            let sess_v = Arc::clone(ctx.session);
            let plat_v = Arc::clone(ctx.platform);
            let ctrl_v = Arc::clone(&started.control);
            let ids_v = Arc::clone(&self.latest_video_ids);
            let paused_v = Arc::clone(&self.video_paused_flag);
            let scale_v = Arc::clone(&self.display_scale);
            let coord_v = Arc::clone(&self.desktop_coordinator);
            let ext_caps_v = Arc::clone(&self.peer_ext_caps);
            let capture_epoch = coord_v.epoch();
            let kf_unfrozen_tx = self.keyframe_unfrozen_tx.clone();
            let mut awaiting_post_switch_idr =
                base_gop > 0 || coord_v.awaiting_interactive_keyframe();
            self.video_pump = Some(tokio::spawn(async move {
                let mut congestion_kf_dedup = KeyframeRequestDedup::new();
                while let Some(mut frame) = v_rx.recv().await {
                    if paused_v.load(Ordering::Acquire) {
                        continue;
                    }
                    // Second pre-send epoch verification: drop any stale-epoch or isolated-desktop frame!
                    if !coord_v.can_publish_video(capture_epoch) {
                        continue;
                    }
                    if awaiting_post_switch_idr || coord_v.awaiting_interactive_keyframe() {
                        if frame.header.is_keyframe() {
                            awaiting_post_switch_idr = false;
                        } else {
                            // Never emit an undecodable P-frame after a display switch or desktop
                            // transition before the new GOP IDR lands.
                            ctrl_v.request_keyframe();
                            continue;
                        }
                    }
                    let frame_dims = (frame.header.width, frame.header.height);
                    if frame_dims != last_sent_dims && frame_dims.0 >= 2 && frame_dims.1 >= 2 {
                        let prev_dims = last_sent_dims;
                        last_sent_dims = frame_dims;
                        let orientation = if frame_dims.0 >= frame_dims.1 {
                            Orientation::Landscape
                        } else {
                            Orientation::Portrait
                        };
                        let scale = scale_v.load(Ordering::Acquire).clamp(1, 3);
                        info!(
                            "Passive capture dimension change detected: {}x{} -> {}x{} ({:?}, scale={}x); sending DisplayChanged",
                            prev_dims.0,
                            prev_dims.1,
                            frame_dims.0,
                            frame_dims.1,
                            orientation,
                            scale
                        );
                        {
                            let plat_geo = Arc::clone(&plat_v);
                            let dev_geo = target_dev_v.clone();
                            let epoch_geo = coord_v.epoch();
                            let (fw, fh) = frame_dims;
                            let _ = tokio::task::spawn_blocking(move || {
                                let active_dev =
                                    dev_geo.or_else(|| plat_geo.active_display_device_name());
                                plat_geo.refresh_shared_geometry(
                                    epoch_geo,
                                    active_dev.as_deref().map(|dev| (dev, fw, fh)),
                                );
                            })
                            .await;
                        }
                        if let Err(err) = sess_v
                            .send_control(&ControlMessage::DisplayChanged {
                                width: frame_dims.0,
                                height: frame_dims.1,
                                scale,
                                orientation,
                                color_primaries: color_primaries_v.clone(),
                                color_transfer: color_transfer_v.clone(),
                            })
                            .await
                        {
                            warn!(
                                "Video frame pump stopped on passive DisplayChanged send error: {err}"
                            );
                            break;
                        }
                        if ext_caps_v.lock().map(|g| g.2).unwrap_or(false)
                            && let Some(geom_store) = plat_v.shared_display_geometry()
                            && let Err(err) =
                                sess_v.send_control(&geom_store.to_wire_message()).await
                        {
                            warn!(
                                "Video frame pump stopped on passive DisplayGeometryV2 send error: {err}"
                            );
                            break;
                        }
                    }
                    frame.header.gop_id = frame.header.gop_id.saturating_add(base_gop);
                    frame.header.frame_id = frame.header.frame_id.saturating_add(base_frame);
                    if let Some(ref t) = telemetry
                        && t.is_enabled()
                    {
                        t.record_encode_us(frame.encode_us);
                        t.set_target_hz(ctrl_v.target_fps() as u16);
                        let (disp, ref_drop, qfull) = ctrl_v.take_drop_counters();
                        if disp > 0 || ref_drop > 0 || qfull > 0 {
                            t.add_drop_counters(disp, ref_drop, qfull);
                        }
                        let measured = ctrl_v.measured_fps_x100();
                        if measured > 0 {
                            t.set_actual_hz_x100(measured);
                        }
                    }
                    let (prev_gop, prev_frame) = unpack_video_ids(ids_v.load(Ordering::Acquire));
                    ids_v.store(
                        pack_video_ids(
                            prev_gop.max(frame.header.gop_id),
                            prev_frame.max(frame.header.frame_id),
                        ),
                        Ordering::Release,
                    );
                    if !coord_v.can_publish_video(capture_epoch) {
                        continue;
                    }
                    let frame_was_keyframe = frame.header.is_keyframe();
                    let send_epoch = sess_v.path_epoch();
                    match sess_v.send_video_frame(frame.header, frame.payload).await {
                        Ok(congested) => {
                            if frame_was_keyframe
                                && coord_v.mark_interactive_keyframe_delivered(capture_epoch)
                            {
                                let _ = kf_unfrozen_tx.try_send(capture_epoch);
                            }
                            if congested {
                                let rtt = sess_v.rtt();
                                let cur_stats = sess_v.connection_abr_stats_snapshot();
                                let sample = TransportStatsSample {
                                    rtt,
                                    cwnd_bytes: cur_stats.cwnd_bytes,
                                    ..TransportStatsSample::default()
                                };
                                let action =
                                    sess_v.on_stream_abr_sample_for_epoch(send_epoch, sample, true);
                                if let Ok(mut slot) = latest_abr.lock() {
                                    *slot = action;
                                }
                                ctrl_v.set_target_bitrate_kbps(action.target_bitrate_kbps);
                                ctrl_v.set_target_fps(action.target_fps);
                                if congestion_kf_dedup.should_accept_congestion(Instant::now(), rtt)
                                {
                                    ctrl_v.request_keyframe();
                                }
                            }
                        }
                        Err(err) => {
                            warn!("Video frame pump stopped on transport send error: {err}");
                            break;
                        }
                    }
                }
            }));

            self.active_sig = Some(sig);
            self.started = Some(started);
        } else {
            warn!("HostPlatform::start_video_session returned None; video capture did not start");
        }
    }

    fn control(&self) -> Option<&Arc<CaptureControl>> {
        self.started.as_ref().map(|v| &v.control)
    }
}

struct VideoRestartContext<'a> {
    session: &'a Arc<VelaSession>,
    platform: &'a Arc<dyn HostPlatform>,
    telemetry: &'a Option<Arc<SessionTelemetry>>,
    latest_abr: &'a Arc<Mutex<AbrAction>>,
    capture_target_tx: &'a mpsc::UnboundedSender<CaptureTargetEvent>,
}

enum RestartPolicy {
    /// Explicit reconfiguration and recovery must produce a fresh capture even at the same size.
    Always,
    /// Capability and quality resync may keep the running capture when its signature matches.
    IfChanged,
}

fn clamped_latest_abr_bitrate_kbps(latest_abr: &Mutex<AbrAction>) -> u32 {
    latest_abr
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .target_bitrate_kbps
        .max(800)
}

/// Computes the sustainable pixel-media video goodput (kbps) available to feed Layer-3 BPP DRS in
/// `VelaRtc` mode after deducting audio, `VelaRtc` shard/UDP/QUIC packet header share (~3.5%),
/// and active FEC parity (`fec_overhead_pct`), without dividing by `enc_gain_ewma`.
fn sustainable_rtc_video_budget_kbps(
    wire_budget_kbps: u32,
    audio_kbps: u32,
    fec_overhead_pct: u8,
) -> u32 {
    let after_audio = wire_budget_kbps.saturating_sub(audio_kbps);
    let after_headers = (u64::from(after_audio) * 965) / 1_000;
    let fec_denom = 100u64 + u64::from(fec_overhead_pct.min(100));
    ((after_headers * 100) / fec_denom).max(600) as u32
}

/// Resolves the active capture/MFT FPS for video pipeline restarts from the latest ABR target
/// (clamped within `[30, abr_max_fps]`) instead of blindly booting MFT at `abr_max_fps` (`120`),
/// preventing `MF_MT_FRAME_RATE=120` vs `60fps` capture clock-rate mismatches on WAN rotation.
fn resolve_active_abr_fps(latest_abr: &Mutex<AbrAction>, abr_max_fps: u8) -> u8 {
    let cap = abr_max_fps.clamp(30, 120);
    let abr_fps = latest_abr
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .target_fps;
    if abr_fps >= 15 {
        abr_fps.clamp(30, cap)
    } else {
        cap
    }
}

/// Synchronizes `latest_abr` and pushes an updated [`AbrAction`] into the active
/// [`CaptureControl`] immediately (shared by the 250ms stats/DRS tick, roam resets, and the
/// 0ms `VelaSession::subscribe_abr_action()` event-driven feedback hook).
///
/// Only latches `*last_applied = Some(action)` once a live [`CaptureControl`] is mounted in
/// `shared_ctrl`, so an early pre-`Hello` or mid-restart watch notification never masks the first
/// post-attach control sync. Returns `true` when `action` was newly applied to an active
/// [`CaptureControl`].
fn apply_abr_action_to_capture_control(
    action: AbrAction,
    latest_abr: &Mutex<AbrAction>,
    shared_ctrl: &Mutex<Option<Arc<CaptureControl>>>,
    last_applied: &mut Option<AbrAction>,
    update_is_wan: Option<bool>,
    request_keyframe: bool,
) -> bool {
    *latest_abr.lock().unwrap_or_else(|e| e.into_inner()) = action;
    let guard = shared_ctrl.lock().unwrap_or_else(|e| e.into_inner());
    let Some(ctrl) = guard.as_ref() else {
        *last_applied = None;
        return false;
    };
    let changed = *last_applied != Some(action);
    if changed || update_is_wan.is_some() || request_keyframe {
        *last_applied = Some(action);
        if let Some(is_wan) = update_is_wan {
            ctrl.set_is_wan(is_wan);
        }
        if changed || update_is_wan.is_some() {
            ctrl.set_target_bitrate_kbps(action.target_bitrate_kbps);
            ctrl.set_target_fps(action.target_fps);
        }
        if request_keyframe {
            ctrl.request_keyframe();
        }
    }
    changed
}

/// Runs the QUIC accept loop for `server`, serving one active Android client session at a time.
pub async fn run_server_loop(
    server: Arc<VelaServer>,
    platform: Arc<dyn HostPlatform>,
    status_tx: watch::Sender<SessionStatusSnapshot>,
) {
    run_server_loop_with_control(server, platform, status_tx, SessionControlHandle::new()).await;
}

struct ActiveSessionGuard {
    control: SessionControlHandle,
    status_tx: watch::Sender<SessionStatusSnapshot>,
}

impl Drop for ActiveSessionGuard {
    fn drop(&mut self) {
        self.control.set_active(None);
        let _ = self.status_tx.send(SessionStatusSnapshot::default());
    }
}

/// Runs the QUIC accept loop for `server` with a shared `SessionControlHandle` so desktop UI /
/// tray actions can cleanly disconnect an active session and a newly authenticated reconnect
/// immediately supersedes a stale half-open session instead of waiting 20s for QUIC idle timeout.
pub async fn run_server_loop_with_control(
    server: Arc<VelaServer>,
    platform: Arc<dyn HostPlatform>,
    status_tx: watch::Sender<SessionStatusSnapshot>,
    control: SessionControlHandle,
) {
    let mut server = Some(server);
    let mut pending_next: Option<VelaSession> = None;
    let mut came_from_supersede = false;
    loop {
        let (session, from_supersede) = match pending_next.take() {
            Some(s) => {
                let prev = came_from_supersede;
                came_from_supersede = false;
                (s, prev)
            }
            None => {
                let Some(srv) = server.as_ref() else {
                    break;
                };
                match srv.accept().await {
                    Some(s) => (s, false),
                    None => break,
                }
            }
        };
        let host_auth = server.as_ref().map(|srv| Arc::clone(srv.auth()));
        let host_port = server
            .as_ref()
            .and_then(|srv| srv.local_addr().ok())
            .map(|a| a.port())
            .unwrap_or(0);
        let session = Arc::new(session);
        control.set_active(Some(Arc::clone(&session)));
        let _active_guard = ActiveSessionGuard {
            control: control.clone(),
            status_tx: status_tx.clone(),
        };
        let superseded = Arc::new(AtomicBool::new(false));
        let mut sess_fut = Box::pin(handle_session_with_endpoints(
            Arc::clone(&session),
            Arc::clone(&platform),
            status_tx.clone(),
            WARM_PAUSE_GRACE_DURATION,
            Arc::clone(&superseded),
            from_supersede,
            host_auth,
            host_port,
            None,
        ));
        let res = loop {
            tokio::select! {
                biased;
                done = &mut sess_fut => break done,
                next = async {
                    match server.as_ref() {
                        Some(srv) => srv.accept().await,
                        None => None,
                    }
                }, if pending_next.is_none() && server.is_some() => {
                    match next {
                        Some(new_sess) => {
                            info!(
                                "New verified client '{}' arrived while session '{}' was active; superseding stale session immediately",
                                new_sess.remote_label(),
                                session.remote_label()
                            );
                            superseded.store(true, Ordering::SeqCst);
                            session.close();
                            pending_next = Some(new_sess);
                            came_from_supersede = true;
                        }
                        None => {
                            // Drop our `Arc<VelaServer>` immediately before awaiting slow capture/VDD
                            // session teardown so UDP `:47890` unbinds in <100ms for session handoff.
                            server = None;
                            break sess_fut.await;
                        }
                    }
                }
            }
        };
        if let Err(err) = res {
            warn!("Vela session ended: {err}");
        }
    }
}

/// Drives one connected `VelaSession` until disconnect or transport close.
pub async fn handle_session(
    session: Arc<VelaSession>,
    platform: Arc<dyn HostPlatform>,
    status_tx: watch::Sender<SessionStatusSnapshot>,
) -> Result<()> {
    handle_session_with_grace(session, platform, status_tx, WARM_PAUSE_GRACE_DURATION).await
}

async fn handle_session_with_grace(
    session: Arc<VelaSession>,
    platform: Arc<dyn HostPlatform>,
    status_tx: watch::Sender<SessionStatusSnapshot>,
    warm_pause_grace: Duration,
) -> Result<()> {
    handle_session_with_options(
        session,
        platform,
        status_tx,
        warm_pause_grace,
        Arc::new(AtomicBool::new(false)),
        false,
        None,
    )
    .await
}

type DirectEndpointsProvider = Arc<dyn Fn(u16) -> Option<ControlMessage> + Send + Sync>;

fn build_local_host_direct_endpoints(port: u16) -> Option<ControlMessage> {
    if port == 0 {
        return None;
    }
    let (lan_ipv4, tailscale_ip) = crate::pairing::detect_local_ipv4s();
    let global_ipv6s = crate::pairing::detect_local_global_ipv6s();
    if lan_ipv4.is_empty() && tailscale_ip.is_empty() && global_ipv6s.is_empty() {
        return None;
    }
    Some(ControlMessage::HostDirectEndpoints {
        lan_ipv4,
        tailscale_ip,
        global_ipv6s,
        port,
    })
}

async fn push_initial_direct_endpoints_if_capable(
    session: &Arc<VelaSession>,
    host_port: u16,
    pushed: &Arc<AtomicBool>,
    provider: &Option<DirectEndpointsProvider>,
) {
    if host_port == 0 || !session.is_rtc_peer_capable() {
        return;
    }
    if pushed.swap(true, Ordering::AcqRel) {
        return;
    }
    let msg_opt = if let Some(custom) = provider {
        custom(host_port)
    } else {
        tokio::task::spawn_blocking(move || build_local_host_direct_endpoints(host_port))
            .await
            .ok()
            .flatten()
    };
    if let Some(msg) = msg_opt {
        if let ControlMessage::HostDirectEndpoints {
            ref lan_ipv4,
            ref tailscale_ip,
            ref global_ipv6s,
            port,
        } = msg
        {
            info!(
                "Pushing HostDirectEndpoints to RTC-capable peer: lan={lan_ipv4} ts={tailscale_ip} ipv6s={global_ipv6s:?} port={port}"
            );
        }
        let _ = session.send_control(&msg).await;
    }
}

/// Selects the initial ABR bitrate (kbps) based on the remote peer's network class:
/// - Loopback / USB ADB tunnel (`127.0.0.0/8`, `::1`, `::ffff:127.0.0.1`): `45_000` kbps
/// - RFC 1918 / link-local private LAN (`10/8`, `172.16/12`, `192.168/16`, `169.254/16`,
///   IPv6 ULA `fc00::/7`, IPv6 link-local `fe80::/10`): `35_000` kbps
/// - Public WAN / Tailscale CGNAT (`100.64.0.0/10`) / relay: `20_000` kbps
pub fn initial_bitrate_kbps_for_ip(ip: std::net::IpAddr) -> u32 {
    match ip {
        std::net::IpAddr::V4(v4) => {
            if v4.is_loopback() {
                45_000
            } else if v4.is_private() || v4.is_link_local() {
                35_000
            } else {
                20_000
            }
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(mapped_v4) = v6.to_ipv4_mapped() {
                return initial_bitrate_kbps_for_ip(std::net::IpAddr::V4(mapped_v4));
            }
            if v6.is_loopback() {
                45_000
            } else {
                let segs = v6.segments();
                let is_tailscale_v6 = segs[0] == 0xfd7a && segs[1] == 0x115c && segs[2] == 0xa1e0;
                let is_ula = (segs[0] & 0xfe00) == 0xfc00;
                let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
                if !is_tailscale_v6 && (is_ula || is_link_local) {
                    35_000
                } else {
                    20_000
                }
            }
        }
    }
}

/// Returns `true` only when the virtual display panel's physical refresh ceiling must be raised
/// to satisfy `requested_hz`. Lowering or repeating a refresh rate within an already-higher VDD
/// ceiling (e.g. `120Hz -> 60Hz -> 120Hz`) is handled purely by `CaptureControl::set_target_fps()`
/// with zero `ChangeDisplaySettingsExW` modeset, zero game swapchain reset, and zero NVENC restart.
fn should_reconfigure_vdd_refresh(active_vdd_hz: Option<u16>, requested_hz: u16) -> bool {
    active_vdd_hz.is_none_or(|cur_hz| cur_hz < requested_hz)
}

async fn handle_session_with_options(
    session: Arc<VelaSession>,
    platform: Arc<dyn HostPlatform>,
    status_tx: watch::Sender<SessionStatusSnapshot>,
    warm_pause_grace: Duration,
    superseded_by_next: Arc<AtomicBool>,
    came_from_supersede: bool,
    host_auth: Option<Arc<HostAuthManager>>,
) -> Result<()> {
    handle_session_with_endpoints(
        session,
        platform,
        status_tx,
        warm_pause_grace,
        superseded_by_next,
        came_from_supersede,
        host_auth,
        0,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn handle_session_with_endpoints(
    session: Arc<VelaSession>,
    platform: Arc<dyn HostPlatform>,
    status_tx: watch::Sender<SessionStatusSnapshot>,
    warm_pause_grace: Duration,
    superseded_by_next: Arc<AtomicBool>,
    came_from_supersede: bool,
    host_auth: Option<Arc<HostAuthManager>>,
    host_port: u16,
    direct_endpoints_provider: Option<DirectEndpointsProvider>,
) -> Result<()> {
    // Ensure the active streaming host process retains `HIGH_PRIORITY_CLASS` with Windows 11
    // EcoQoS/timer throttling disabled (including after auto-update relaunches or sleep/wake).
    crate::service::elevate_host_process_priority();
    // Keep Windows system timer resolution at 1ms for the entire connected streaming session so
    // `tokio::time::sleep_until` and the `vela-rtc` pacer wake at 1ms instead of 15.625ms.
    let _high_res_timer = crate::service::HighResolutionTimerGuard::acquire_1ms();
    let audio_frame_10ms_flag = Arc::new(AtomicBool::new(session.can_send_audio_datagram()));
    let remote_addr = session.remote_label();
    let initial_caps = InitialVideoCapabilities {
        max_bitrate_kbps: ABR_HARD_MAX_KBPS,
        max_fps: 60,
    };
    let initial_policy = session.current_initial_video_policy(initial_caps);
    let initial_path_id = session.path_identity();
    let is_usb_loopback = initial_path_id.is_usb_bridge;
    let transport_kind = coarse_transport_kind_for_identity(initial_path_id);
    let dedup = Arc::new(Mutex::new(ClipboardDedup::default()));
    let initial_bitrate_kbps = initial_policy.initial_bitrate_kbps;
    let _ = session.set_abr_caps(ABR_HARD_MAX_KBPS, initial_policy.max_fps);
    session.seed_abr_cold_start(initial_bitrate_kbps, initial_policy.initial_fps);
    let latest_abr = Arc::new(Mutex::new(session.current_abr_action()));
    let resolution_ladder = Arc::new(Mutex::new(
        crate::capture::EncodeResolutionLadder::new_smooth_motion(1920, 1080),
    ));
    let (res_change_tx, mut res_change_rx) = mpsc::channel::<(u16, u16, &'static str)>(4);
    let pending_offers =
        PendingFileOfferRegistry::for_host_peer(host_auth.clone(), session.peer_auth_id());
    let sent_icon_bundles = Arc::new(Mutex::new(HashSet::<String>::new()));
    let session_start = Instant::now();
    let session_lease_gen = platform.begin_vdd_lease_generation();
    let initial_probe_lock = platform.probe_lock_state();
    let desktop_coordinator = platform.desktop_coordinator().unwrap_or_else(|| {
        Arc::new(DesktopCoordinator::new(
            crate::service::current_windows_session_id().unwrap_or(1),
            &initial_probe_lock,
            DesktopCapabilities::from_system_privilege(initial_probe_lock.service_unlock_available),
        ))
    });
    let _ = desktop_coordinator.on_state_change(&initial_probe_lock);
    platform.set_desktop_epoch(desktop_coordinator.epoch());
    platform.set_logical_delta_mode(false);
    let is_locked_flag = Arc::new(AtomicBool::new(
        !desktop_coordinator.state().is_interactive(),
    ));
    let peer_ext_caps = Arc::new(Mutex::new((0u16, false, false)));
    let mut sent_ext_caps_ack = false;
    let mut sent_media_caps_v2 = false;
    let (desktop_transition_tx, mut desktop_transition_rx) =
        mpsc::unbounded_channel::<(LockStateSnapshot, DesktopTransitionAction)>();
    let (keyframe_unfrozen_tx, mut keyframe_unfrozen_rx) = mpsc::channel::<u64>(8);
    let (lock_still_unfrozen_tx, mut lock_still_unfrozen_rx) = mpsc::channel::<u64>(8);
    let mut uac_guard_unfreeze_deadline: Option<tokio::time::Instant> = None;
    let last_remote_input_ms = Arc::new(AtomicU64::new(0));
    let known_window_ids = Arc::new(Mutex::new(HashSet::<u32>::new()));
    let suppressed_return_ids = Arc::new(Mutex::new(HashSet::<u32>::new()));
    let has_vdd_flag = Arc::new(AtomicBool::new(false));
    let video_paused_flag = Arc::new(AtomicBool::new(false));
    let client_cursor_flag = Arc::new(AtomicBool::new(true));
    let profile_store = platform.workspace_profile_store();
    let telemetry = platform.telemetry();
    let client_mic = platform
        .client_mic_receiver()
        .unwrap_or_else(|| Arc::new(ClientMicReceiver::new()));
    client_mic.on_session_ended();
    platform.set_windows_native_keys(false);

    // Enforce transport-level file-transfer authorization BEFORE any `0x04` stream touches disk.
    {
        let offers_auth = pending_offers.clone();
        session.set_file_transfer_authorizer(move |transfer_id, size_bytes| {
            offers_auth.is_authorized(transfer_id, size_bytes)
        });
    }

    let mut status = SessionStatusSnapshot {
        connected: true,
        client_name: String::new(),
        remote_addr,
        rtt_ms: 0,
        bitrate_kbps: initial_bitrate_kbps,
        audio_streaming: false,
        active_gamepads: Vec::new(),
        via_usb_bridge: is_usb_loopback,
        hello_completed: false,
        protocol_data_seen: false,
        transport_kind: transport_kind.to_string(),
        path_kind: Some(initial_policy.path_kind.as_wire().to_string()),
        transport_mode: Some(transport_mode_wire(session.video_transport_mode()).to_string()),
        loss_permille: None,
        actual_send_kbps: None,
        adaptation_reason: Some("cold_start".to_string()),
        encode_width: None,
        encode_height: None,
    };
    let _ = status_tx.send(status.clone());

    let (gamepad_rumble_tx, mut gamepad_rumble_rx) = mpsc::channel::<GamepadRumbleEvent>(64);
    let gamepad_rumble_task = {
        let sess_gp = Arc::clone(&session);
        tokio::spawn(async move {
            while let Some(ev) = gamepad_rumble_rx.recv().await {
                if sess_gp
                    .send_control(&ev.to_control_message())
                    .await
                    .is_err()
                {
                    break;
                }
            }
        })
    };

    let (auto_follow_tx, mut auto_follow_rx) = mpsc::channel::<AutoFollowTrigger>(16);
    let (gdi_input_tx, mut gdi_input_rx) = mpsc::channel::<()>(8);
    let active_display_is_virtual = Arc::new(AtomicBool::new(true));
    let input_state = Arc::new(tokio::sync::Mutex::new(SessionInputState::new(
        session_start,
    )));
    let fast_input_task = spawn_fast_input_task_with_hooks(
        Arc::clone(&session),
        Arc::clone(&platform),
        session_start,
        Arc::clone(&desktop_coordinator),
        Arc::clone(&last_remote_input_ms),
        host_auth.clone(),
        FastInputTaskHooks {
            input_state: Arc::clone(&input_state),
            auto_follow_tx: Some(auto_follow_tx.clone()),
            gdi_input_tx: Some(gdi_input_tx),
            active_display_is_virtual: Arc::clone(&active_display_is_virtual),
        },
    );
    let file_accept_task = file_transfer::spawn_file_accept_task(
        Arc::clone(&session),
        Arc::clone(&platform),
        pending_offers.clone(),
    );
    let client_mic_task =
        client_mic::spawn_client_mic_task(Arc::clone(&session), Arc::clone(&client_mic));

    let auto_follow_task = {
        let sess_af = Arc::clone(&session);
        let plat_af = Arc::clone(&platform);
        let sent_icons_af = Arc::clone(&sent_icon_bundles);
        let known_af = Arc::clone(&known_window_ids);
        let suppressed_af = Arc::clone(&suppressed_return_ids);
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
                let suppressed_scan = Arc::clone(&suppressed_af);
                let pulled_any = tokio::task::spawn_blocking(move || {
                    let windows = plat_scan.list_windows();
                    let fg_wid = plat_scan.foreground_window_id();
                    let mut candidates = {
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
                    if let Ok(mut suppressed) = suppressed_scan.lock() {
                        // Keep explicit return suppression only while that window stays foreground;
                        // once focus moves away and the user clicks it in the taskbar later, pull it.
                        suppressed.retain(|&id| fg_wid == Some(id));
                        if let Some(activated) = select_activated_follow_window_id(
                            &windows,
                            fg_wid,
                            &suppressed,
                            remote_active,
                            local_hid_idle,
                            has_vdd,
                        ) && !candidates.contains(&activated)
                        {
                            candidates.push(activated);
                        }
                    }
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

    let binary_asset_recv_task = {
        let sess = Arc::clone(&session);
        let plat = Arc::clone(&platform);
        let dedup_ref = Arc::clone(&dedup);
        tokio::spawn(async move {
            while let Ok((hdr, payload)) = sess.recv_binary_asset().await {
                if hdr.asset_kind != AssetKind::ClipboardImage || !plat.clipboard_sync_enabled() {
                    continue;
                }
                if let Some((mime, content_hash, bytes)) =
                    decode_clipboard_image_binary_asset(&payload)
                    && bytes.len() <= MAX_CLIPBOARD_IMAGE_BYTES
                {
                    let should_apply = dedup_ref
                        .lock()
                        .map(|mut d| d.record_image(&content_hash, &bytes))
                        .unwrap_or(false);
                    if should_apply {
                        plat.set_clipboard_image(&mime, &bytes);
                    }
                }
            }
        })
    };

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

    let is_wan_flag = Arc::new(AtomicBool::new(!crate::audio::is_lan_or_usb_path(
        initial_policy.path_kind,
    )));
    let active_audio_kbps = Arc::new(AtomicU32::new(0));
    let audio_stream_gen = Arc::new(AtomicU64::new(0));
    session.set_audio_bitrate_kbps(0);
    let mut video_handles = ActiveVideoHandles::new(
        Arc::clone(&video_paused_flag),
        Arc::clone(&desktop_coordinator),
        keyframe_unfrozen_tx.clone(),
        Arc::clone(&peer_ext_caps),
        Arc::clone(&is_wan_flag),
    );
    let abr_task = {
        let sess_abr = Arc::clone(&session);
        let latest_ref = Arc::clone(&latest_abr);
        let ctrl_ref = Arc::clone(&video_handles.shared_ctrl);
        let paused_abr = Arc::clone(&video_paused_flag);
        let is_wan_abr = Arc::clone(&is_wan_flag);
        let audio_kbps_abr = Arc::clone(&active_audio_kbps);
        let status_tx_abr = status_tx.clone();
        let ladder_ref = Arc::clone(&resolution_ladder);
        let has_vdd_abr = Arc::clone(&has_vdd_flag);
        let res_tx = res_change_tx.clone();
        tokio::spawn(async move {
            let first_tick = tokio::time::Instant::now() + Duration::from_millis(250);
            let mut tick = tokio::time::interval_at(first_tick, Duration::from_millis(250));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut abr_rx = sess_abr.subscribe_abr_action();
            let mut prev_stats = sess_abr.connection_abr_stats_snapshot();
            let mut prev_tick_at = Instant::now();
            let mut last_applied: Option<AbrAction> = None;
            let mut last_logged_state: Option<(VideoTransportMode, u32, u8)> = None;
            let mut last_log_at = Instant::now();
            let mut ticks_since_publish: u32 = 0;
            let mut last_published_path_kind = initial_policy.path_kind.as_wire().to_string();
            let mut last_published_mode =
                transport_mode_wire(sess_abr.video_transport_mode()).to_string();
            let mut last_adaptation_reason = "cold_start";
            let mut path_baseline_kbps = initial_policy.initial_bitrate_kbps;
            let mut four_k_guard = crate::capture::FourKBitrateDownscaleGuard::new(1920, 1080);
            loop {
                let is_event_push = tokio::select! {
                    biased;
                    changed = abr_rx.changed() => {
                        if changed.is_err() || sess_abr.is_closed() {
                            break;
                        }
                        true
                    }
                    _ = tick.tick() => {
                        if sess_abr.is_closed() {
                            break;
                        }
                        false
                    }
                };
                let now = Instant::now();
                let caps_now = sess_abr.abr_caps();
                if let Some((_new_epoch, new_id, new_policy, _roam_action)) = sess_abr
                    .poll_path_change_and_reset(InitialVideoCapabilities {
                        max_bitrate_kbps: caps_now.0,
                        max_fps: caps_now.1,
                    })
                {
                    let new_is_wan = !crate::audio::is_lan_or_usb_path(new_policy.path_kind);
                    is_wan_abr.store(new_is_wan, Ordering::Release);
                    crate::capture::set_session_wan_hint(new_is_wan);
                    sync_session_audio_bitrate_on_path_change(
                        &sess_abr,
                        &audio_kbps_abr,
                        new_is_wan,
                    );
                    // Consume the watch update published by `on_path_changed` / audio reserve sync
                    // so we apply the authoritative post-audio roam action once without self-waking.
                    let effective_roam_action = *abr_rx.borrow_and_update();
                    path_baseline_kbps = new_policy
                        .initial_bitrate_kbps
                        .max(effective_roam_action.target_bitrate_kbps);
                    last_adaptation_reason = "roam_reset";
                    let _ = apply_abr_action_to_capture_control(
                        effective_roam_action,
                        &latest_ref,
                        &ctrl_ref,
                        &mut last_applied,
                        Some(new_is_wan),
                        true,
                    );
                    let pk = new_policy.path_kind.as_wire().to_string();
                    let tk = coarse_transport_kind_for_identity(new_id).to_string();
                    let tm = transport_mode_wire(sess_abr.video_transport_mode()).to_string();
                    last_published_path_kind = pk.clone();
                    last_published_mode = tm.clone();
                    ticks_since_publish = 0;
                    status_tx_abr.send_modify(|s| {
                        s.via_usb_bridge = new_id.is_usb_bridge;
                        s.transport_kind = tk;
                        s.path_kind = Some(pk);
                        s.transport_mode = Some(tm);
                        s.bitrate_kbps = if paused_abr.load(Ordering::Relaxed) {
                            0
                        } else {
                            effective_roam_action.target_bitrate_kbps
                        };
                        s.adaptation_reason = Some(last_adaptation_reason.to_string());
                    });
                    prev_stats = sess_abr.connection_abr_stats_snapshot();
                    prev_tick_at = now;
                    continue;
                }

                if is_event_push {
                    let pushed = *abr_rx.borrow_and_update();
                    let is_paused = paused_abr.load(Ordering::Relaxed);
                    if !is_paused && pushed.target_bitrate_kbps > path_baseline_kbps {
                        path_baseline_kbps = pushed.target_bitrate_kbps;
                    }
                    let action_changed = apply_abr_action_to_capture_control(
                        pushed,
                        &latest_ref,
                        &ctrl_ref,
                        &mut last_applied,
                        None,
                        false,
                    );
                    let cur_mode_wire =
                        transport_mode_wire(sess_abr.video_transport_mode()).to_string();
                    let mode_changed = cur_mode_wire != last_published_mode;
                    if action_changed || mode_changed {
                        last_published_mode = cur_mode_wire.clone();
                        status_tx_abr.send_modify(|s| {
                            s.bitrate_kbps = if is_paused {
                                0
                            } else {
                                pushed.target_bitrate_kbps
                            };
                            s.transport_mode = Some(cur_mode_wire);
                        });
                    }
                    continue;
                }

                let elapsed = now.saturating_duration_since(prev_tick_at);
                let rtt = sess_abr.rtt();
                let cur_stats = sess_abr.connection_abr_stats_snapshot();
                let sample_epoch = sess_abr.path_epoch();
                let actual_send_kbps = if elapsed >= Duration::from_millis(100) {
                    let sent_bytes_delta =
                        cur_stats.sent_bytes.saturating_sub(prev_stats.sent_bytes);
                    let kbps = ((sent_bytes_delta as f64 * 8.0) / (elapsed.as_secs_f64() * 1000.0))
                        .round()
                        .clamp(0.0, u32::MAX as f64) as u32;
                    Some(kbps)
                } else {
                    None
                };
                let sample = TransportStatsSample {
                    rtt,
                    lost_packets_delta: cur_stats
                        .lost_packets
                        .saturating_sub(prev_stats.lost_packets),
                    sent_packets_delta: cur_stats
                        .sent_packets
                        .saturating_sub(prev_stats.sent_packets),
                    congestion_events_delta: cur_stats
                        .congestion_events
                        .saturating_sub(prev_stats.congestion_events),
                    cwnd_bytes: cur_stats.cwnd_bytes,
                    actual_send_kbps,
                };
                prev_stats = cur_stats;
                prev_tick_at = now;

                let mode = sess_abr.video_transport_mode();
                let action = sess_abr.on_stream_abr_sample_for_epoch(sample_epoch, sample, false);
                // Mark `abr_rx` seen when it holds the exact action we just computed so the 250ms
                // tick doesn't self-trigger a redundant `abr_rx.changed()` wakeup, while preserving
                // any newer concurrent `0x18` feedback update that raced ahead of `action`.
                if *abr_rx.borrow() == action {
                    let _ = abr_rx.borrow_and_update();
                }
                let is_paused = paused_abr.load(Ordering::Relaxed);
                if !is_paused && action.target_bitrate_kbps > path_baseline_kbps {
                    path_baseline_kbps = action.target_bitrate_kbps;
                }
                if let Ok(mut slot) = latest_ref.lock() {
                    *slot = action;
                }
                let rtc_tel = sess_abr.rtc_sender_telemetry();
                let loss_permille = if mode == VideoTransportMode::VelaRtc
                    && rtc_tel.feedback_received > 0
                {
                    Some(
                        (rtc_tel.recent_feedback_loss_rate.clamp(0.0, 1.0) * 1000.0).round() as u32,
                    )
                } else if sample.sent_packets_delta > 0 {
                    let rate = (sample.lost_packets_delta as f64
                        / sample.sent_packets_delta as f64)
                        .clamp(0.0, 1.0);
                    Some((rate * 1000.0).round() as u32)
                } else {
                    None
                };
                let rtt_ms = if rtt.is_zero() {
                    0
                } else {
                    (rtt.as_micros().min(u32::MAX as u128) as u32 / 1000).max(1)
                };
                let is_congested = is_resolution_ladder_congested(
                    is_paused,
                    loss_permille,
                    sample.congestion_events_delta,
                    rtc_tel.bandwidth_usage,
                );
                let media_budget_kbps = if mode == VideoTransportMode::VelaRtc {
                    sustainable_rtc_video_budget_kbps(
                        rtc_tel.wire_budget_kbps,
                        audio_kbps_abr.load(Ordering::Relaxed),
                        rtc_tel.fec_overhead_pct,
                    )
                } else {
                    action.target_bitrate_kbps
                };
                let is_static_text =
                    !is_congested && sample.actual_send_kbps.is_some_and(|send| send < 600);
                let bitrate_reduced = media_budget_kbps
                    <= (path_baseline_kbps.saturating_mul(85) / 100)
                    || media_budget_kbps <= 5_000;
                let is_healthy = !is_paused
                    && loss_permille.is_none_or(|l| l <= 5)
                    && sample.congestion_events_delta == 0
                    && rtc_tel.bandwidth_usage != vela_transport::rtc::BandwidthUsage::Overusing
                    && rtt_ms > 0
                    && rtt_ms < 100;
                let can_upscale = is_resolution_ladder_healthy_for_upscale(
                    is_paused,
                    loss_permille,
                    sample.congestion_events_delta,
                    rtc_tel.bandwidth_usage,
                    rtt_ms,
                    media_budget_kbps,
                );

                if !is_paused {
                    // Enable 4K BPP protection (`enforce_4k_guard = true`) on BOTH physical 4K
                    // monitors and 4K virtual displays (`VDD`), GPU-scaling encoder output to
                    // 2560x1440 / 1920x1080 below 18 Mbps without mutating the desktop 4K DPI mode.
                    let _ = &has_vdd_abr;
                    let step = {
                        let mut guard = ladder_ref.lock().unwrap_or_else(|e| e.into_inner());
                        if mode == VideoTransportMode::VelaRtc {
                            crate::capture::coordinate_resolution_step_bpp(
                                &mut guard,
                                &mut four_k_guard,
                                now,
                                true,
                                media_budget_kbps,
                                is_static_text,
                                action.target_fps,
                            )
                        } else {
                            crate::capture::coordinate_resolution_step(
                                &mut guard,
                                &mut four_k_guard,
                                now,
                                true,
                                is_congested,
                                bitrate_reduced,
                                can_upscale,
                                media_budget_kbps,
                                action.target_fps,
                            )
                        }
                    };
                    if let Some((new_w, new_h, reason)) = step {
                        last_adaptation_reason = reason;
                        let _ = res_tx.try_send((new_w, new_h, reason));
                    } else if is_congested {
                        last_adaptation_reason = "congestion_bitrate";
                    } else if is_healthy && last_adaptation_reason != "cold_start" {
                        last_adaptation_reason = "healthy";
                    }
                }

                let should_log_abr = !is_paused
                    && match last_logged_state {
                        None => true,
                        Some((prev_m, prev_kbps, prev_fps)) => {
                            prev_m != mode
                                || prev_fps != action.target_fps
                                || (action.target_bitrate_kbps.abs_diff(prev_kbps) * 10
                                    >= prev_kbps.max(1))
                                || now.saturating_duration_since(last_log_at)
                                    >= Duration::from_secs(30)
                        }
                    };
                if should_log_abr {
                    last_logged_state = Some((mode, action.target_bitrate_kbps, action.target_fps));
                    last_log_at = now;
                    info!(
                        "[abr] mode={:?} target={}kbps wire={}kbps gain={:.2}x {}fps rtt={}ms cwnd={}KiB send={}kbps lost={}/{} cong={} rtc(loss={:.1}% acked={}k fec={}% rtx={} pli={} locked={}) reason={}",
                        mode,
                        action.target_bitrate_kbps,
                        rtc_tel.wire_budget_kbps,
                        rtc_tel.enc_gain_ewma,
                        action.target_fps,
                        rtt_ms,
                        sample.cwnd_bytes / 1024,
                        sample.actual_send_kbps.unwrap_or(0),
                        sample.lost_packets_delta,
                        sample.sent_packets_delta,
                        sample.congestion_events_delta,
                        rtc_tel.recent_feedback_loss_rate * 100.0,
                        rtc_tel.acked_receive_kbps.unwrap_or(0),
                        rtc_tel.fec_overhead_pct,
                        rtc_tel.retransmits_sent,
                        rtc_tel.pli_received,
                        rtc_tel.stream_locked,
                        last_adaptation_reason,
                    );
                }
                let action_changed = apply_abr_action_to_capture_control(
                    action,
                    &latest_ref,
                    &ctrl_ref,
                    &mut last_applied,
                    None,
                    false,
                );
                let cur_path_kind = sess_abr.path_identity().kind.as_wire().to_string();
                let cur_mode_wire = transport_mode_wire(mode).to_string();
                ticks_since_publish = ticks_since_publish.saturating_add(1);
                let important_change = action_changed
                    || cur_path_kind != last_published_path_kind
                    || cur_mode_wire != last_published_mode;
                if important_change || ticks_since_publish >= 4 {
                    ticks_since_publish = 0;
                    last_published_path_kind = cur_path_kind.clone();
                    last_published_mode = cur_mode_wire.clone();
                    let cur_enc = ladder_ref
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .current_dimensions();
                    let reason_owned = last_adaptation_reason.to_string();
                    status_tx_abr.send_modify(|s| {
                        s.rtt_ms = rtt_ms;
                        s.bitrate_kbps = if is_paused {
                            0
                        } else {
                            action.target_bitrate_kbps
                        };
                        s.path_kind = Some(cur_path_kind);
                        s.transport_mode = Some(cur_mode_wire);
                        s.loss_permille = loss_permille;
                        s.actual_send_kbps = actual_send_kbps;
                        s.adaptation_reason = Some(reason_owned);
                        s.encode_width = if is_paused { None } else { Some(cur_enc.0) };
                        s.encode_height = if is_paused { None } else { Some(cur_enc.1) };
                    });
                }
            }
        })
    };
    let mut audio_pump_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut cursor_pump_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut active_app_pump_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut lock_pump_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut gdi_pump: Option<LockGdiPump> = None;
    let mut last_lock_app_dismiss: Option<Instant> = None;
    let display_thumb_flight = ThumbnailSingleFlight::new();
    let window_thumb_flight = ThumbnailSingleFlight::new();

    // Default to `true` so frame 0 hides the host cursor consistently on handshake/reconnect when
    // modern clients render the remote cursor overlay; `ClientCapabilities { supports_client_cursor: false }`
    // flips it back to `false` cleanly for legacy/agent clients.
    let mut client_cursor_enabled = true;
    let mut keyframe_req_dedup = KeyframeRequestDedup::new();
    let mut client_supports_hevc_10bit: Option<bool> = None;
    let mut client_supports_hdr_pq = false;
    let mut has_completed_hello = false;
    let mut sent_rtc_caps = false;
    let mut active_profile_key = String::new();
    let mut current_placement = DisplayPlacement::Corner;
    let mut current_color_mode = VideoColorMode::Auto;
    let mut current_codec = VideoCodec::Hevc;
    let mut current_req_width: u16 = 0;
    let mut current_req_height: u16 = 0;
    let mut current_req_scale: u8 = 1;
    let mut current_req_orientation = Orientation::Landscape;
    let mut current_enc_width: u16 = 1920;
    let mut current_enc_height: u16 = 1080;
    let mut current_enc_scale: u8 = 1;
    let mut current_enc_orientation = Orientation::Landscape;
    let mut current_target_hz: u16 = 60;
    let mut active_vdd_hz: Option<u16> = None;
    let mut active_device_name: Option<String> = None;
    let mut desired_display_target: Option<String> = None;
    let mut vdd_attached_spec: Option<(VirtualDisplaySpec, Option<String>)> = None;
    let mut active_target_is_virtual = false;
    let mut active_display_id = "virtual".to_string();
    let mut video_paused = false;
    let mut is_agent_client = false;
    let mut emergency_stop_mounted = false;
    let (emergency_stop_tx, mut emergency_stop_rx) = mpsc::channel::<()>(1);
    let mut warm_pause_deadline: Option<tokio::time::Instant> = None;

    let (capture_target_tx, mut capture_target_rx) =
        mpsc::unbounded_channel::<CaptureTargetEvent>();
    let video_restart_ctx = VideoRestartContext {
        session: &session,
        platform: &platform,
        telemetry: &telemetry,
        latest_abr: &latest_abr,
        capture_target_tx: &capture_target_tx,
    };
    let direct_endpoints_pushed = Arc::new(AtomicBool::new(false));
    let rtc_caps_task = {
        let sess_rtc = Arc::clone(&session);
        let ep_pushed = Arc::clone(&direct_endpoints_pushed);
        let ep_provider = direct_endpoints_provider.clone();
        tokio::spawn(async move {
            let mut replied_stream = false;
            while let Ok(caps) = sess_rtc.recv_rtc_capabilities().await {
                if !replied_stream {
                    let _ = sess_rtc
                        .send_rtc_capabilities_stream(VelaSession::local_rtc_capabilities_header())
                        .await;
                    replied_stream = true;
                }
                push_initial_direct_endpoints_if_capable(
                    &sess_rtc,
                    host_port,
                    &ep_pushed,
                    &ep_provider,
                )
                .await;
                info!(
                    "Negotiated peer RtcCapabilities (0x09): v{}, max_dgram={}B, fec=0x{:02x}, adaptive={}",
                    caps.version, caps.max_datagram_bytes, caps.fec_schemes, caps.adaptive_enabled
                );
            }
        })
    };

    let persist_profile = |store: &Option<Arc<WorkspaceProfileStore>>,
                           client_name: &str,
                           placement: DisplayPlacement,
                           refresh_hz: u16,
                           color_mode: VideoColorMode,
                           scale: u8,
                           display_target: Option<&str>| {
        if let Some(s) = store.as_ref() {
            s.upsert(
                client_name,
                WorkspaceProfile {
                    display_placement: placement.wire_value().to_string(),
                    target_refresh_hz: refresh_hz,
                    color_mode: color_mode.as_wire().to_string(),
                    preferred_scale: scale,
                    preferred_display_target: display_target.and_then(sanitize_display_target),
                    updated_at_epoch_sec: 0,
                },
            );
        }
    };

    let session_result: Result<()> = async {
        'session_loop: loop {
            let (msg, from_agent_follow) = {
                let recv_fut = session.recv_control();
                tokio::pin!(recv_fut);
                loop {
                    active_display_is_virtual.store(
                        active_display_id.eq_ignore_ascii_case("virtual"),
                        Ordering::Release,
                    );
                    tokio::select! {
                        biased;
                        Some(()) = gdi_input_rx.recv() => {
                            if !desktop_coordinator.state().is_interactive()
                                && let Some(ref pump) = gdi_pump
                            {
                                pump.notify_input();
                            }
                        },
                        Some(()) = emergency_stop_rx.recv() => {
                            warn!("Double-Esc emergency stop triggered during active Agent session");
                            // 1. Immediately clear local pending input/state (<5ms).
                            platform.release_all_keys();
                            platform.reset_ax_tree_session();
                            platform.stop_emergency_stop_monitor();
                            emergency_stop_mounted = false;
                            // 2. Send AgentError(52, code="EMERGENCY_STOP") and flush Stream 0 first.
                            let stop_msg = ControlMessage::AgentError {
                                request_id: 0,
                                code: crate::emergency_stop::EMERGENCY_STOP_ERROR_CODE.into(),
                                message: crate::emergency_stop::EMERGENCY_STOP_ERROR_MESSAGE.into(),
                                retryable: false,
                            };
                            let _ = tokio::time::timeout(
                                Duration::from_millis(20),
                                session.send_control(&stop_msg),
                            )
                            .await;
                            // Let QUIC Stream 0 flush the packet before CONNECTION_CLOSE
                            // (returns immediately if peer closes upon receiving EMERGENCY_STOP).
                            tokio::task::yield_now().await;
                            let _ = tokio::time::timeout(
                                Duration::from_millis(15),
                                &mut recv_fut,
                            )
                            .await;
                            // 3. Close QUIC connection cleanly.
                            session.close();
                            break 'session_loop;
                        },
                        recv_res = &mut recv_fut => match recv_res {
                            Ok(m) => break (m, false),
                            Err(_) => break 'session_loop,
                        },
                        Some((new_w, new_h, reason)) = res_change_rx.recv() => {
                            if has_completed_hello
                                && !video_paused
                                && desktop_coordinator.state().is_interactive()
                                && (new_w != current_enc_width || new_h != current_enc_height)
                            {
                                current_enc_width = new_w;
                                current_enc_height = new_h;
                                let desktop_is_hdr =
                                    platform.is_active_display_hdr(active_device_name.as_deref());
                                let effective_color = effective_video_color_mode(
                                    current_color_mode,
                                    client_supports_hevc_10bit,
                                    client_supports_hdr_pq,
                                    desktop_is_hdr,
                                );
                                let profile = resolve_capture_color_profile(
                                    current_codec,
                                    effective_color,
                                    desktop_is_hdr,
                                );
                                let (color_primaries, color_transfer) =
                                    display_color_metadata_for_profile(profile);
                                let _ = session
                                    .send_control(&ControlMessage::DisplayChanged {
                                        width: new_w,
                                        height: new_h,
                                        scale: current_enc_scale,
                                        orientation: current_enc_orientation,
                                        color_primaries,
                                        color_transfer,
                                    })
                                    .await;
                                let cur_action = session.current_abr_action();
                                let req = VideoSessionRequest {
                                    width: new_w,
                                    height: new_h,
                                    fps: cur_action.target_fps.min(session.abr_caps().1).max(30),
                                    bitrate_kbps: cur_action.target_bitrate_kbps.max(800),
                                    codec: current_codec,
                                    hide_cursor: client_cursor_enabled,
                                    color_mode: effective_color,
                                    target_device_name: active_device_name.clone(),
                                };
                                video_handles
                                    .restart(
                                        &video_restart_ctx,
                                        req,
                                        current_enc_scale,
                                        profile,
                                        RestartPolicy::Always,
                                    )
                                    .await;
                                status_tx.send_modify(|s| {
                                    s.encode_width = Some(new_w);
                                    s.encode_height = Some(new_h);
                                    s.adaptation_reason = Some(reason.to_string());
                                });
                            }
                        },
                        Some((snap, action)) = desktop_transition_rx.recv() => {
                            uac_guard_unfreeze_deadline = None;
                            if action.changed {
                                input_state.lock().await.reset_lock_wake_cooldown();
                            }
                            if should_auto_dismiss_lock_app_for_snapshot(
                                &snap,
                                desktop_coordinator.capabilities().can_switch_desktop,
                            ) && last_lock_app_dismiss
                                .is_none_or(|t| t.elapsed() >= Duration::from_millis(1_500))
                            {
                                last_lock_app_dismiss = Some(Instant::now());
                                let plat_d = Arc::clone(&platform);
                                tokio::task::spawn_blocking(move || {
                                    if plat_d.dismiss_lock_app_curtain_if_needed() {
                                        plat_d.wake_lock_monitor();
                                    }
                                });
                            }
                            if session
                                .send_control(&lock_snapshot_to_control_message(&snap))
                                .await
                                .is_err()
                            {
                                break 'session_loop;
                            }
                            let (ext_ver, send_v2, send_geom_v2) = peer_ext_caps
                                .lock()
                                .map(|g| *g)
                                .unwrap_or((0, false, false));
                            if send_v2
                                && session
                                    .send_control(
                                        &desktop_coordinator.to_desktop_state_v2_for_version(ext_ver),
                                    )
                                    .await
                                    .is_err()
                            {
                                break 'session_loop;
                            }
                            if !action.next_state.is_interactive() {
                                // Non-interactive (`PreLogon | Locked | SecurePrompt | Transitioning | AccessDenied`):
                                // 1. Pause/stop WGC/MF video pipeline WITHOUT detaching VDD so open
                                //    windows stay put during UAC or short lock!
                                warm_pause_deadline = None;
                                video_handles.stop().await;
                                if let Some(prev) = gdi_pump.take() {
                                    prev.stop_async().await;
                                }
                                // 2. Rebind SharedDisplayGeometry & effective target strictly to Primary (0, 0).
                                let plat_prim = Arc::clone(&platform);
                                let epoch_prim = action.desktop_epoch;
                                let (prim_w, prim_h, prim_scale, prim_orient, prim_dev, displays_msg) =
                                    tokio::task::spawn_blocking(move || {
                                        bind_non_interactive_primary_display(&plat_prim, epoch_prim)
                                    })
                                    .await
                                    .unwrap_or_else(|_| {
                                        bind_non_interactive_primary_display(&platform, epoch_prim)
                                    });
                                active_target_is_virtual = false;
                                active_display_id = "primary".to_string();
                                active_display_is_virtual.store(false, Ordering::Release);
                                active_device_name = prim_dev;
                                has_vdd_flag.store(false, Ordering::Relaxed);
                                current_enc_width = prim_w;
                                current_enc_height = prim_h;
                                current_enc_scale = prim_scale;
                                current_enc_orientation = prim_orient;
                                status_tx.send_modify(|s| {
                                    s.encode_width = Some(prim_w);
                                    s.encode_height = Some(prim_h);
                                });
                                if has_completed_hello {
                                    let _ = session
                                        .send_control(&ControlMessage::DisplayChanged {
                                            width: prim_w,
                                            height: prim_h,
                                            scale: prim_scale,
                                            orientation: prim_orient,
                                            color_primaries: Some("bt709".to_string()),
                                            color_transfer: Some("sdr".to_string()),
                                        })
                                        .await;
                                    let _ = session.send_control(&displays_msg).await;
                                    if send_geom_v2
                                        && let Some(geom_store) = platform.shared_display_geometry()
                                    {
                                        let _ =
                                            session.send_control(&geom_store.to_wire_message()).await;
                                    }
                                }
                                // 3. Start ~6 FPS GDI lock still pump on PreLogon | Locked | SecurePrompt.
                                if desktop_coordinator.can_publish_lock_still(action.desktop_epoch) {
                                    gdi_pump = Some(LockGdiPump::start(
                                        Arc::clone(&session),
                                        Arc::clone(&platform),
                                        Arc::clone(&video_handles.latest_video_ids),
                                        Arc::clone(&video_paused_flag),
                                        Arc::clone(&client_cursor_flag),
                                        Arc::clone(&desktop_coordinator),
                                        lock_still_unfrozen_tx.clone(),
                                        action.desktop_epoch,
                                    ));
                                }
                            } else if action.rebuild_interactive_capture {
                                // Transition `-> Interactive`: stop LockGdiPump, restore
                                // `desired_display_target` (calling `ensure_virtual_display` if
                                // `"virtual"` isn't already live at the desired spec), rebind
                                // SharedDisplayGeometry, emit DisplayChanged + HostDisplaysUpdate +
                                // DisplayGeometryV2, and start WgcMfPipeline!
                                if let Some(prev) = gdi_pump.take() {
                                    prev.stop_async().await;
                                }
                                let effective_desired = match desired_display_target.as_deref() {
                                    Some(t) => t,
                                    None if platform.prefers_virtual_display() => "virtual",
                                    None => "primary",
                                };
                                let wants_physical = matches!(
                                    parse_display_target(effective_desired),
                                    Some(
                                        DisplayTargetRequest::Primary
                                            | DisplayTargetRequest::Physical(_)
                                    )
                                );
                                let req_w = if current_req_width == 0 {
                                    1920
                                } else {
                                    current_req_width
                                };
                                let req_h = if current_req_height == 0 {
                                    1080
                                } else {
                                    current_req_height
                                };
                                let (enc_w, enc_h, resolved_scale, resolved_orientation, resolved_dev) =
                                    if wants_physical {
                                        let target_owned = effective_desired.to_string();
                                        let plat_enum = Arc::clone(&platform);
                                        let monitors = tokio::task::spawn_blocking(move || {
                                            plat_enum.enumerate_displays()
                                        })
                                        .await
                                        .unwrap_or_default();
                                        let disp = platform.display_status();
                                        let (ew, eh, escale, eorient, edev, eid) =
                                            resolve_physical_target_geometry(
                                                &target_owned,
                                                &monitors,
                                                &disp,
                                            );
                                        active_target_is_virtual = false;
                                        active_vdd_hz = None;
                                        active_display_id = eid;
                                        active_display_is_virtual.store(
                                            active_display_id.eq_ignore_ascii_case("virtual"),
                                            Ordering::Release,
                                        );
                                        has_vdd_flag.store(false, Ordering::Relaxed);
                                        platform.bind_session_display_target(edev.clone(), false);
                                        (ew, eh, escale, eorient, edev)
                                    } else {
                                        let spec = VirtualDisplaySpec {
                                            width: req_w,
                                            height: req_h,
                                            refresh_hz: current_target_hz,
                                            scale: current_req_scale,
                                            orientation: current_req_orientation,
                                            placement: current_placement,
                                        };
                                        let plat_check = Arc::clone(&platform);
                                        let live_monitors = tokio::task::spawn_blocking(move || {
                                            plat_check.enumerate_displays()
                                        })
                                        .await
                                        .unwrap_or_default();
                                        let reusable_vdd_mon =
                                            vdd_attached_spec.as_ref().and_then(|(prev_spec, prev_dev)| {
                                                if *prev_spec != spec {
                                                    return None;
                                                }
                                                live_monitors
                                                    .iter()
                                                    .find(|m| {
                                                        m.is_virtual
                                                            && (!platform
                                                                .virtual_display_as_primary()
                                                                || m.is_primary)
                                                            && prev_dev.as_deref().is_none_or(|d| {
                                                                m.device_name.eq_ignore_ascii_case(d)
                                                            })
                                                    })
                                                    .cloned()
                                            });
                                        if let Some(existing_vdd) = reusable_vdd_mon {
                                            let (ew, eh) = compute_encode_dimensions(
                                                existing_vdd.width,
                                                existing_vdd.height,
                                                req_w,
                                                req_h,
                                            );
                                            let escale = spec.scale.clamp(1, 3);
                                            let eorient = if ew >= eh {
                                                Orientation::Landscape
                                            } else {
                                                Orientation::Portrait
                                            };
                                            let edev = (!existing_vdd.device_name.trim().is_empty())
                                                .then(|| existing_vdd.device_name.clone());
                                            active_target_is_virtual = true;
                                            active_vdd_hz = Some(current_target_hz);
                                            active_display_id = "virtual".to_string();
                                            active_display_is_virtual.store(true, Ordering::Release);
                                            has_vdd_flag.store(edev.is_some(), Ordering::Relaxed);
                                            platform.bind_session_display_target(edev.clone(), true);
                                            (ew, eh, escale, eorient, edev)
                                        } else {
                                            platform.bind_session_display_target(None, true);
                                            let plat_vdd = Arc::clone(&platform);
                                            let vdd_res = tokio::task::spawn_blocking(move || {
                                                plat_vdd.ensure_virtual_display(spec)
                                            })
                                            .await
                                            .ok()
                                            .flatten();
                                            let disp = platform.display_status();
                                            let fallback_dev = platform.active_display_device_name();
                                            let (ew, eh, escale, eorient, edev) =
                                                resolve_display_geometry(
                                                    vdd_res.as_ref(),
                                                    &disp,
                                                    fallback_dev,
                                                    req_w,
                                                    req_h,
                                                );
                                            let is_actually_virtual = match vdd_res.as_ref() {
                                                Some(res) => res.is_virtual(),
                                                None => disp.has_virtual_display && edev.is_some(),
                                            };
                                            if is_actually_virtual {
                                                vdd_attached_spec = Some((spec, edev.clone()));
                                            } else {
                                                vdd_attached_spec = None;
                                            }
                                            active_target_is_virtual = is_actually_virtual;
                                            active_vdd_hz =
                                                is_actually_virtual.then_some(current_target_hz);
                                            has_vdd_flag.store(
                                                edev.is_some() && is_actually_virtual,
                                                Ordering::Relaxed,
                                            );
                                            platform.bind_session_display_target(
                                                edev.clone(),
                                                is_actually_virtual,
                                            );
                                            active_display_id = if is_actually_virtual {
                                                "virtual".to_string()
                                            } else {
                                                let monitors = platform.enumerate_displays();
                                                display_id_for_device(&monitors, edev.as_deref())
                                            };
                                            active_display_is_virtual.store(
                                                active_display_id.eq_ignore_ascii_case("virtual"),
                                                Ordering::Release,
                                            );
                                            (ew, eh, escale, eorient, edev)
                                        }
                                    };
                                current_enc_width = enc_w;
                                current_enc_height = enc_h;
                                current_enc_scale = resolved_scale;
                                current_enc_orientation = resolved_orientation;
                                active_device_name = resolved_dev;
                                resolution_ladder
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .reset_base(enc_w, enc_h);
                                keyframe_req_dedup.reset();
                                {
                                    let plat_geo = Arc::clone(&platform);
                                    let dev_geo = active_device_name.clone();
                                    let epoch_geo = action.desktop_epoch;
                                    let _ = tokio::task::spawn_blocking(move || {
                                        plat_geo.refresh_shared_geometry(
                                            epoch_geo,
                                            dev_geo.as_deref().map(|d| (d, enc_w, enc_h)),
                                        );
                                    })
                                    .await;
                                }
                                if active_target_is_virtual {
                                    let plat_hdr = Arc::clone(&platform);
                                    let hdr_eligible = session_eligible_for_virtual_display_hdr(
                                        current_codec,
                                        client_supports_hevc_10bit,
                                        client_supports_hdr_pq,
                                        current_color_mode,
                                    );
                                    let color_req = current_color_mode;
                                    let _ = tokio::task::spawn_blocking(move || {
                                        plat_hdr
                                            .reconcile_virtual_display_hdr(hdr_eligible, color_req)
                                    })
                                    .await;
                                }
                                let desktop_is_hdr =
                                    platform.is_active_display_hdr(active_device_name.as_deref());
                                let effective_color = effective_video_color_mode(
                                    current_color_mode,
                                    client_supports_hevc_10bit,
                                    client_supports_hdr_pq,
                                    desktop_is_hdr,
                                );
                                let profile = resolve_capture_color_profile(
                                    current_codec,
                                    effective_color,
                                    desktop_is_hdr,
                                );
                                let (color_primaries, color_transfer) =
                                    display_color_metadata_for_profile(profile);
                                status_tx.send_modify(|s| {
                                    s.encode_width = Some(enc_w);
                                    s.encode_height = Some(enc_h);
                                });
                                if has_completed_hello {
                                    let _ = session
                                        .send_control(&ControlMessage::DisplayChanged {
                                            width: enc_w,
                                            height: enc_h,
                                            scale: resolved_scale,
                                            orientation: resolved_orientation,
                                            color_primaries,
                                            color_transfer,
                                        })
                                        .await;
                                    let displays_msg = build_session_displays_update(
                                        &platform,
                                        &active_display_id,
                                        active_target_is_virtual,
                                        current_req_width,
                                        current_req_height,
                                        current_req_scale,
                                        current_req_orientation,
                                        current_enc_width,
                                        current_enc_height,
                                        current_enc_scale,
                                    );
                                    let _ = session.send_control(&displays_msg).await;
                                    if send_geom_v2
                                        && let Some(geom_store) = platform.shared_display_geometry()
                                    {
                                        let _ =
                                            session.send_control(&geom_store.to_wire_message()).await;
                                    }
                                    if !video_paused {
                                        let abr_max_fps = session.abr_caps().1;
                                        let req = VideoSessionRequest {
                                            width: current_enc_width,
                                            height: current_enc_height,
                                            fps: resolve_active_abr_fps(&latest_abr, abr_max_fps),
                                            bitrate_kbps: clamped_latest_abr_bitrate_kbps(&latest_abr),
                                            codec: current_codec,
                                            hide_cursor: client_cursor_enabled,
                                            color_mode: effective_color,
                                            target_device_name: active_device_name.clone(),
                                        };
                                        video_handles
                                            .restart(
                                                &video_restart_ctx,
                                                req,
                                                current_enc_scale,
                                                profile,
                                                RestartPolicy::Always,
                                            )
                                            .await;
                                    }
                                }
                            }
                            continue;
                        }
                        Some(unfrozen_lock_epoch) = lock_still_unfrozen_rx.recv() => {
                            if has_completed_hello
                                && desktop_coordinator.epoch() == unfrozen_lock_epoch
                                && !desktop_coordinator.state().is_interactive()
                            {
                                if client_cursor_enabled && !video_paused {
                                    restart_cursor_pump(
                                        &mut cursor_pump_task,
                                        &platform,
                                        &session,
                                        &desktop_coordinator,
                                    );
                                }
                                if desktop_coordinator.state() == DesktopState::SecurePrompt {
                                    let remaining_guard =
                                        desktop_coordinator.remaining_secure_prompt_guard();
                                    if remaining_guard.is_zero() {
                                        let (ext_ver, send_v2, _) = peer_ext_caps
                                            .lock()
                                            .map(|g| *g)
                                            .unwrap_or((0, false, false));
                                        if send_v2 {
                                            let _ = session
                                                .send_control(
                                                    &desktop_coordinator
                                                        .to_desktop_state_v2_for_version(ext_ver),
                                                )
                                                .await;
                                        }
                                    } else {
                                        uac_guard_unfreeze_deadline = Some(
                                            tokio::time::Instant::now() + remaining_guard,
                                        );
                                    }
                                } else {
                                    let (ext_ver, send_v2, _) = peer_ext_caps
                                        .lock()
                                        .map(|g| *g)
                                        .unwrap_or((0, false, false));
                                    if send_v2 {
                                        let _ = session
                                            .send_control(
                                                &desktop_coordinator
                                                    .to_desktop_state_v2_for_version(ext_ver),
                                            )
                                            .await;
                                    }
                                }
                            }
                            continue;
                        }
                        _ = async {
                            match uac_guard_unfreeze_deadline {
                                Some(deadline) => tokio::time::sleep_until(deadline).await,
                                None => std::future::pending::<()>().await,
                            }
                        } => {
                            uac_guard_unfreeze_deadline = None;
                            if has_completed_hello
                                && desktop_coordinator.state() == DesktopState::SecurePrompt
                            {
                                let (ext_ver, send_v2, _) = peer_ext_caps
                                    .lock()
                                    .map(|g| *g)
                                    .unwrap_or((0, false, false));
                                if send_v2 {
                                    let _ = session
                                        .send_control(
                                            &desktop_coordinator
                                                .to_desktop_state_v2_for_version(ext_ver),
                                        )
                                        .await;
                                }
                            }
                            continue;
                        }
                        Some(_unfrozen_epoch) = keyframe_unfrozen_rx.recv() => {
                            if has_completed_hello && desktop_coordinator.allows_normal_input() {
                                if !platform.is_display_target_missing() {
                                    platform.inject_input_with_policy(
                                        &InputEvent::PointerMove {
                                            x_norm: 0.5,
                                            y_norm: 0.5,
                                        },
                                        DesktopSwitchPolicy::DefaultOnly,
                                    );
                                }
                                if client_cursor_enabled && !video_paused {
                                    restart_cursor_pump(
                                        &mut cursor_pump_task,
                                        &platform,
                                        &session,
                                        &desktop_coordinator,
                                    );
                                }
                                let (ext_ver, send_v2, _) = peer_ext_caps
                                    .lock()
                                    .map(|g| *g)
                                    .unwrap_or((0, false, false));
                                if send_v2 {
                                    let _ = session
                                        .send_control(
                                            &desktop_coordinator
                                                .to_desktop_state_v2_for_version(ext_ver),
                                        )
                                        .await;
                                }
                            }
                            continue;
                        }
                        Some(target_event) = capture_target_rx.recv() => {
                            if !has_completed_hello {
                                continue;
                            }
                            match target_event {
                                CaptureTargetEvent::ReboundVirtual {
                                    device_name,
                                    width,
                                    height,
                                } => {
                                    info!(
                                        "Capture rebound to live virtual display '{}' ({}x{}); syncing session target & display list",
                                        device_name, width, height
                                    );
                                    let dims_changed =
                                        width != current_enc_width || height != current_enc_height;
                                    active_device_name = Some(device_name.clone());
                                    active_target_is_virtual = true;
                                    active_display_id = "virtual".to_string();
                                    active_display_is_virtual.store(true, Ordering::Release);
                                    has_vdd_flag.store(true, Ordering::Relaxed);
                                    platform.bind_session_display_target(Some(device_name), true);
                                    if dims_changed && width >= 2 && height >= 2 {
                                        current_enc_width = width;
                                        current_enc_height = height;
                                        resolution_ladder
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner())
                                            .reset_base(width, height);
                                        current_enc_orientation = if width >= height {
                                            Orientation::Landscape
                                        } else {
                                            Orientation::Portrait
                                        };
                                        let desktop_is_hdr = platform
                                            .is_active_display_hdr(active_device_name.as_deref());
                                        let effective_color = effective_video_color_mode(
                                            current_color_mode,
                                            client_supports_hevc_10bit,
                                            client_supports_hdr_pq,
                                            desktop_is_hdr,
                                        );
                                        let profile = resolve_capture_color_profile(
                                            current_codec,
                                            effective_color,
                                            desktop_is_hdr,
                                        );
                                        let (color_primaries, color_transfer) =
                                            display_color_metadata_for_profile(profile);
                                        session
                                            .send_control(&ControlMessage::DisplayChanged {
                                                width: current_enc_width,
                                                height: current_enc_height,
                                                scale: current_enc_scale,
                                                orientation: current_enc_orientation,
                                                color_primaries,
                                                color_transfer,
                                            })
                                            .await?;
                                    }
                                    let displays_msg = build_session_displays_update(
                                        &platform,
                                        &active_display_id,
                                        active_target_is_virtual,
                                        current_req_width,
                                        current_req_height,
                                        current_req_scale,
                                        current_req_orientation,
                                        current_enc_width,
                                        current_enc_height,
                                        current_enc_scale,
                                    );
                                    session.send_control(&displays_msg).await?;
                                    if client_cursor_enabled && !video_paused {
                                        restart_cursor_pump(
                                            &mut cursor_pump_task,
                                            &platform,
                                            &session,
                                            &desktop_coordinator,
                                        );
                                    }
                                }
                                CaptureTargetEvent::FallbackPhysical {
                                    device_name,
                                    width,
                                    height,
                                    reason,
                                } => {
                                    warn!(
                                        "Capture fell back to physical display {:?} ({}x{}): {}; syncing honest DisplayChanged + HostDisplaysUpdate without closing session",
                                        device_name, width, height, reason
                                    );
                                    let monitors = platform.enumerate_displays();
                                    let resolved_id =
                                        display_id_for_device(&monitors, device_name.as_deref());
                                    let resolved_scale = device_name
                                        .as_deref()
                                        .and_then(|dev| {
                                            monitors
                                                .iter()
                                                .find(|m| m.device_name.eq_ignore_ascii_case(dev))
                                                .map(|m| m.scale.clamp(1, 3))
                                        })
                                        .unwrap_or(1);
                                    active_device_name = device_name.clone();
                                    active_target_is_virtual = false;
                                    active_vdd_hz = None;
                                    active_display_id = resolved_id;
                                    active_display_is_virtual.store(
                                        active_display_id.eq_ignore_ascii_case("virtual"),
                                        Ordering::Release,
                                    );
                                    has_vdd_flag.store(false, Ordering::Relaxed);
                                    platform.bind_session_display_target(device_name, false);
                                    if width >= 2 && height >= 2 {
                                        current_enc_width = width;
                                        current_enc_height = height;
                                        resolution_ladder
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner())
                                            .reset_base(width, height);
                                        current_enc_orientation = if width >= height {
                                            Orientation::Landscape
                                        } else {
                                            Orientation::Portrait
                                        };
                                    }
                                    current_enc_scale = resolved_scale;
                                    video_handles.set_display_scale(resolved_scale);
                                    let desktop_is_hdr = platform
                                        .is_active_display_hdr(active_device_name.as_deref());
                                    let effective_color = effective_video_color_mode(
                                        current_color_mode,
                                        client_supports_hevc_10bit,
                                        client_supports_hdr_pq,
                                        desktop_is_hdr,
                                    );
                                    let profile = resolve_capture_color_profile(
                                        current_codec,
                                        effective_color,
                                        desktop_is_hdr,
                                    );
                                    let (color_primaries, color_transfer) =
                                        display_color_metadata_for_profile(profile);
                                    session
                                        .send_control(&ControlMessage::DisplayChanged {
                                            width: current_enc_width,
                                            height: current_enc_height,
                                            scale: current_enc_scale,
                                            orientation: current_enc_orientation,
                                            color_primaries,
                                            color_transfer,
                                        })
                                        .await?;
                                    let displays_msg = build_session_displays_update(
                                        &platform,
                                        &active_display_id,
                                        active_target_is_virtual,
                                        current_req_width,
                                        current_req_height,
                                        current_req_scale,
                                        current_req_orientation,
                                        current_enc_width,
                                        current_enc_height,
                                        current_enc_scale,
                                    );
                                    session.send_control(&displays_msg).await?;
                                    if client_cursor_enabled && !video_paused {
                                        restart_cursor_pump(
                                            &mut cursor_pump_task,
                                            &platform,
                                            &session,
                                            &desktop_coordinator,
                                        );
                                    }
                                }
                            }
                        },
                        _ = async {
                            match warm_pause_deadline {
                                Some(deadline) => tokio::time::sleep_until(deadline).await,
                                None => std::future::pending::<()>().await,
                            }
                        } => {
                            warm_pause_deadline = None;
                            if video_paused {
                                info!(
                                    "Warm-pause grace ({:.1}s) expired while still paused; tearing down capture for 0 idle footprint",
                                    warm_pause_grace.as_secs_f32()
                                );
                                video_handles.stop().await;
                            }
                        }
                    }
                }
            };

            // Hard host boundary: dynamically enforce `ClientPermissionTier` keyed by verified peer_id.
            let live_tier = host_auth
                .as_ref()
                .and_then(|auth| session.peer_auth_id().map(|pid| auth.permission_tier(pid)))
                .unwrap_or(ClientPermissionTier::FullControl);
            if let Some(denial) =
                crate::ax_tree::check_permission_tier(live_tier, &msg, &active_display_id)
            {
                let req_id = crate::ax_tree::control_request_id(&msg);
                warn!(
                    "Permission tier {} blocked incoming control message: {}",
                    live_tier.as_str(),
                    denial
                );
                if let ControlMessage::FileOffer { transfer_id, .. } = msg {
                    session.send_control(&ControlMessage::FileResponse {
                        transfer_id, accepted: false, reason: denial.into(),
                    }).await?;
                } else if matches!(msg, ControlMessage::UnlockSessionRequest { .. }) {
                    session
                        .send_control(&ControlMessage::UnlockSessionResponse {
                            request_id: req_id,
                            accepted: false,
                            error_code: Some("TIER_DENIED".into()),
                            message: denial.into(),
                        })
                        .await?;
                } else {
                    session
                        .send_control(&ControlMessage::AgentError {
                            request_id: req_id,
                            code: "TIER_DENIED".into(),
                            message: denial.into(),
                            retryable: false,
                        })
                        .await?;
                }
                continue;
            }

            if has_completed_hello && !matches!(msg, ControlMessage::Hello { .. }) {
                let live_path = session.path_identity();
                let live_via_usb = live_path.is_usb_bridge;
                let live_kind = coarse_transport_kind_for_identity(live_path);
                if !status.protocol_data_seen
                    || status.via_usb_bridge != live_via_usb
                    || status.transport_kind != live_kind
                {
                    status.protocol_data_seen = true;
                    status.via_usb_bridge = live_via_usb;
                    status.transport_kind = live_kind.to_string();
                    let pk = live_path.kind.as_wire().to_string();
                    let tk = status.transport_kind.clone();
                    status_tx.send_modify(|s| {
                        s.protocol_data_seen = true;
                        s.via_usb_bridge = live_via_usb;
                        s.transport_kind = tk;
                        s.path_kind = Some(pk);
                    });
                }
            }

            match msg {
                ControlMessage::Hello {
                    protocol_version: _,
                    client_name,
                    width,
                    height,
                    scale,
                    orientation,
                    prefer_codec,
                    pairing_token: _,
                    client_id,
                } => {
                    warm_pause_deadline = None;
                    uac_guard_unfreeze_deadline = None;
                    video_paused = false;
                    is_agent_client = false;
                    if emergency_stop_mounted {
                        platform.stop_emergency_stop_monitor();
                        emergency_stop_mounted = false;
                    }
                    keyframe_req_dedup.reset();
                    platform.reset_ax_tree_session();
                    platform.set_logical_delta_mode(false);
                    if let Ok(mut caps) = peer_ext_caps.lock() {
                        *caps = (0, false, false);
                    }
                    sent_ext_caps_ack = false;
                    video_paused_flag.store(false, Ordering::Release);
                    if has_completed_hello {
                        video_handles.stop().await;
                        if let Some(prev) = gdi_pump.take() {
                            prev.stop_async().await;
                        }
                    }
                    active_profile_key = client_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&client_name)
                        .to_string();
                    current_req_width = width;
                    current_req_height = height;
                    current_req_scale = scale.clamp(1, 3);
                    current_req_orientation = orientation;
                    current_codec = prefer_codec;
                    current_placement = DisplayPlacement::Corner;
                    current_color_mode = VideoColorMode::Auto;
                    client_supports_hdr_pq = false;
                    current_target_hz = 60;
                    active_vdd_hz = None;
                    desired_display_target = None;

                    if let Some(saved) = profile_store
                        .as_ref()
                        .and_then(|s| s.get(&active_profile_key))
                    {
                        current_placement = saved.placement();
                        current_target_hz = saved.target_refresh_hz.clamp(30, 120);
                        current_color_mode = saved.color_mode_enum();
                        current_req_scale = saved.preferred_scale.clamp(1, 3);
                        desired_display_target = saved
                            .preferred_display_target
                            .as_deref()
                            .and_then(sanitize_display_target);
                        let _ = session.set_abr_caps(ABR_HARD_MAX_KBPS, current_target_hz as u8);
                        info!(
                            "Restored workspace profile for '{}': placement={}, hz={}, color={}, scale={}, target={:?}",
                            active_profile_key,
                            current_placement.wire_value(),
                            current_target_hz,
                            current_color_mode.as_wire(),
                            current_req_scale,
                            desired_display_target
                        );
                    }

                    // Probe authoritative desktop state BEFORE touching VDD or starting capture:
                    // while `!state.is_interactive()` (`PreLogon | Locked | SecurePrompt |
                    // Transitioning | AccessDenied`), NEVER call `ensure_virtual_display` and
                    // NEVER start wasted `WgcMfPipeline` — save `desired_display_target` & VDD
                    // parameters in memory and bind strictly to Primary `(0, 0)`.
                    let initial_lock = platform.probe_lock_state();
                    let _ = desktop_coordinator.on_state_change(&initial_lock);
                    platform.set_desktop_epoch(desktop_coordinator.epoch());
                    let hello_is_interactive = desktop_coordinator.state().is_interactive();
                    is_locked_flag.store(!hello_is_interactive, Ordering::Relaxed);

                    let initial_target = match desired_display_target.as_deref() {
                        Some(t) => t,
                        None if platform.prefers_virtual_display() => "virtual",
                        None => "primary",
                    };
                    let wants_physical = matches!(
                        parse_display_target(initial_target),
                        Some(DisplayTargetRequest::Primary | DisplayTargetRequest::Physical(_))
                    );

                    let (
                        enc_w,
                        enc_h,
                        resolved_scale,
                        resolved_orientation,
                        resolved_dev,
                        hello_displays_msg,
                    ) = if !hello_is_interactive {
                        let plat_prim = Arc::clone(&platform);
                        let epoch_prim = desktop_coordinator.epoch();
                        let (ew, eh, escale, eorient, edev, dmsg) =
                            tokio::task::spawn_blocking(move || {
                                bind_non_interactive_primary_display(&plat_prim, epoch_prim)
                            })
                            .await
                            .unwrap_or_else(|_| {
                                bind_non_interactive_primary_display(&platform, epoch_prim)
                            });
                        active_target_is_virtual = false;
                        active_vdd_hz = None;
                        active_display_id = "primary".to_string();
                        active_display_is_virtual.store(false, Ordering::Release);
                        has_vdd_flag.store(false, Ordering::Relaxed);
                        (ew, eh, escale, eorient, edev, dmsg)
                    } else if wants_physical {
                        // If this session immediately superseded a previous virtual session
                        // whose VDD was kept attached for fast handover, release/detach it now
                        // because this client explicitly targets a physical monitor.
                        if came_from_supersede {
                            vdd_attached_spec = None;
                            let plat_rel = Arc::clone(&platform);
                            let _ = tokio::task::spawn_blocking(move || {
                                plat_rel.restore_virtual_display();
                            })
                            .await;
                        }
                        // Open directly on the saved/configured physical display WITHOUT
                        // creating or flashing a virtual display.
                        let plat_enum = Arc::clone(&platform);
                        let monitors = tokio::task::spawn_blocking(move || {
                            plat_enum.enumerate_displays()
                        })
                        .await
                        .unwrap_or_default();
                        let disp = platform.display_status();
                        let (ew, eh, escale, eorient, edev, eid) =
                            resolve_physical_target_geometry(initial_target, &monitors, &disp);
                        if let Some(msg) =
                            physical_low_refresh_warning(&monitors, edev.as_deref(), false)
                        {
                            warn!("[vela-win-display] {msg}");
                        }
                        active_target_is_virtual = false;
                        active_display_id = eid;
                        active_display_is_virtual.store(
                            active_display_id.eq_ignore_ascii_case("virtual"),
                            Ordering::Release,
                        );
                        has_vdd_flag.store(false, Ordering::Relaxed);
                        platform.bind_session_display_target(edev.clone(), false);
                        let dmsg = build_session_displays_update(
                            &platform,
                            &active_display_id,
                            false,
                            current_req_width,
                            current_req_height,
                            current_req_scale,
                            current_req_orientation,
                            ew,
                            eh,
                            escale,
                        );
                        (ew, eh, escale, eorient, edev, dmsg)
                    } else {
                        platform.bind_session_display_target(None, true);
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
                        let (ew, eh, escale, eorient, edev) = resolve_display_geometry(
                            vdd_res.as_ref(),
                            &disp,
                            fallback_dev,
                            width,
                            height,
                        );
                        let is_actually_virtual = match vdd_res.as_ref() {
                            Some(res) => res.is_virtual(),
                            None => disp.has_virtual_display && edev.is_some(),
                        };
                        if is_actually_virtual {
                            vdd_attached_spec = Some((spec, edev.clone()));
                        } else {
                            vdd_attached_spec = None;
                        }
                        active_target_is_virtual = is_actually_virtual;
                        active_vdd_hz = is_actually_virtual.then_some(current_target_hz);
                        has_vdd_flag.store(
                            edev.is_some() && is_actually_virtual,
                            Ordering::Relaxed,
                        );
                        platform.bind_session_display_target(edev.clone(), is_actually_virtual);
                        active_display_id = if is_actually_virtual {
                            "virtual".to_string()
                        } else {
                            let monitors = platform.enumerate_displays();
                            if let Some(msg) =
                                physical_low_refresh_warning(&monitors, edev.as_deref(), false)
                            {
                                warn!("[vela-win-display] {msg}");
                            }
                            display_id_for_device(&monitors, edev.as_deref())
                        };
                        active_display_is_virtual.store(
                            active_display_id.eq_ignore_ascii_case("virtual"),
                            Ordering::Release,
                        );
                        let dmsg = build_session_displays_update(
                            &platform,
                            &active_display_id,
                            active_target_is_virtual,
                            current_req_width,
                            current_req_height,
                            current_req_scale,
                            current_req_orientation,
                            ew,
                            eh,
                            escale,
                        );
                        (ew, eh, escale, eorient, edev, dmsg)
                    };

                    current_enc_width = enc_w;
                    current_enc_height = enc_h;
                    current_enc_scale = resolved_scale;
                    current_enc_orientation = resolved_orientation;
                    active_device_name = resolved_dev;
                    resolution_ladder
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .reset_base(enc_w, enc_h);
                    if hello_is_interactive {
                        let plat_geo = Arc::clone(&platform);
                        let dev_geo = active_device_name.clone();
                        let epoch_geo = desktop_coordinator.epoch();
                        let _ = tokio::task::spawn_blocking(move || {
                            plat_geo.refresh_shared_geometry(
                                epoch_geo,
                                dev_geo.as_deref().map(|d| (d, enc_w, enc_h)),
                            );
                        })
                        .await;
                    }

                    let live_path = session.path_identity();
                    status.client_name = client_name.clone();
                    status.via_usb_bridge = live_path.is_usb_bridge;
                    status.transport_kind =
                        coarse_transport_kind_for_identity(live_path).to_string();
                    let cn = status.client_name.clone();
                    let via_usb = status.via_usb_bridge;
                    let tk = status.transport_kind.clone();
                    let pk = live_path.kind.as_wire().to_string();
                    status_tx.send_modify(|s| {
                        s.client_name = cn;
                        s.via_usb_bridge = via_usb;
                        s.transport_kind = tk;
                        s.path_kind = Some(pk);
                        s.encode_width = Some(enc_w);
                        s.encode_height = Some(enc_h);
                    });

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

                    session.send_control(&hello_displays_msg).await?;

                    session
                        .send_control(&lock_snapshot_to_control_message(&initial_lock))
                        .await?;

                    if desktop_coordinator.allows_normal_input()
                        && !platform.is_display_target_missing()
                    {
                        platform.inject_input_with_policy(
                            &InputEvent::PointerMove {
                                x_norm: 0.5,
                                y_norm: 0.5,
                            },
                            DesktopSwitchPolicy::DefaultOnly,
                        );
                    }

                    if hello_is_interactive {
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

                    let initial_epoch = desktop_coordinator.epoch();
                    if desktop_coordinator.can_publish_lock_still(initial_epoch) {
                        gdi_pump = Some(LockGdiPump::start(
                            Arc::clone(&session),
                            Arc::clone(&platform),
                            Arc::clone(&video_handles.latest_video_ids),
                            Arc::clone(&video_paused_flag),
                            Arc::clone(&client_cursor_flag),
                            Arc::clone(&desktop_coordinator),
                            lock_still_unfrozen_tx.clone(),
                            initial_epoch,
                        ));
                    } else if should_auto_dismiss_lock_app_for_snapshot(
                        &initial_lock,
                        desktop_coordinator.capabilities().can_switch_desktop,
                    ) {
                        last_lock_app_dismiss = Some(Instant::now());
                        let plat_d = Arc::clone(&platform);
                        tokio::task::spawn_blocking(move || {
                            if plat_d.dismiss_lock_app_curtain_if_needed() {
                                plat_d.wake_lock_monitor();
                            }
                        });
                    }

                    if lock_pump_task.is_none() {
                        let (l_tx, mut l_rx) = mpsc::channel::<LockStateSnapshot>(16);
                        platform.start_lock_monitor(l_tx);
                        let plat_l = Arc::clone(&platform);
                        let locked_l = Arc::clone(&is_locked_flag);
                        let coord_l = Arc::clone(&desktop_coordinator);
                        let trans_tx = desktop_transition_tx.clone();
                        let unlock_canceller_l = input_state.lock().await.unlock_canceller();
                        let seed_lock = initial_lock;
                        lock_pump_task = Some(tokio::spawn(async move {
                            let mut last_lock = seed_lock;
                            while let Some(snap) = l_rx.recv().await {
                                let action = coord_l.on_state_change(&snap);
                                locked_l.store(!action.next_state.is_interactive(), Ordering::SeqCst);
                                plat_l.set_desktop_epoch(action.desktop_epoch);
                                if action.cancel_unlock_typing
                                    || !action.next_state.is_legacy_screen_locked()
                                {
                                    // Immediately abort any in-flight Winlogon unlock typing before
                                    // keystrokes can spill onto the unlocked Default desktop.
                                    unlock_canceller_l.cancel_active();
                                }
                                if snap == last_lock && !action.changed {
                                    continue;
                                }
                                last_lock = snap.clone();
                                if action.release_held_inputs {
                                    // Immediately release held remote keys, mouse buttons,
                                    // synthetic pen contact/range, and active virtual gamepad
                                    // state on ANY desktop state transition!
                                    plat_l.release_all_keys();
                                }
                                if trans_tx.send((snap, action)).is_err() {
                                    break;
                                }
                            }
                        }));
                    }

                    let initial_app = if hello_is_interactive {
                        platform.query_foreground_app()
                    } else {
                        None
                    };
                    if let Some(ref app) = initial_app {
                        session.send_control(&app.to_control_message()).await?;
                    }
                    if active_app_pump_task.is_none() {
                        let (app_tx, mut app_rx) = mpsc::channel::<ActiveAppInfo>(16);
                        platform.start_active_app_watcher(app_tx);
                        let sess_app = Arc::clone(&session);
                        let af_tx_app = auto_follow_tx.clone();
                        let coord_app = Arc::clone(&desktop_coordinator);
                        let mut last_app = initial_app;
                        active_app_pump_task = Some(tokio::spawn(async move {
                            while let Some(info) = app_rx.recv().await {
                                if !coord_app.state().is_interactive() {
                                    continue;
                                }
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

                    let desktop_is_hdr = if hello_is_interactive {
                        platform.is_active_display_hdr(active_device_name.as_deref())
                    } else {
                        false
                    };
                    let effective_color = effective_video_color_mode(
                        current_color_mode,
                        client_supports_hevc_10bit,
                        client_supports_hdr_pq,
                        desktop_is_hdr,
                    );
                    let resolved_profile = resolve_capture_color_profile(
                        prefer_codec,
                        effective_color,
                        desktop_is_hdr,
                    );
                    if hello_is_interactive && resolved_profile.is_hdr_pq() {
                        let (color_primaries, color_transfer) =
                            display_color_metadata_for_profile(resolved_profile);
                        session
                            .send_control(&ControlMessage::DisplayChanged {
                                width: enc_w,
                                height: enc_h,
                                scale: resolved_scale,
                                orientation: resolved_orientation,
                                color_primaries,
                                color_transfer,
                            })
                            .await?;
                    }

                    // Do NOT start wasted WgcMfPipeline while `!hello_is_interactive`!
                    if !video_paused && hello_is_interactive {
                        let abr_max_fps = session.abr_caps().1;
                        let auth_action = session.current_abr_action();
                        let req = VideoSessionRequest {
                            width: enc_w,
                            height: enc_h,
                            fps: auth_action.target_fps.min(abr_max_fps).max(30),
                            bitrate_kbps: auth_action.target_bitrate_kbps.max(800),
                            codec: prefer_codec,
                            hide_cursor: client_cursor_enabled,
                            color_mode: effective_color,
                            target_device_name: active_device_name.clone(),
                        };
                        video_handles
                            .restart(
                                &video_restart_ctx,
                                req,
                                resolved_scale,
                                resolved_profile,
                                RestartPolicy::Always,
                            )
                            .await;
                    }
                    has_completed_hello = true;
                    status.hello_completed = true;
                    let live_path = session.path_identity();
                    status.via_usb_bridge = live_path.is_usb_bridge;
                    status.transport_kind =
                        coarse_transport_kind_for_identity(live_path).to_string();
                    let via_usb = status.via_usb_bridge;
                    let tk = status.transport_kind.clone();
                    let pk = live_path.kind.as_wire().to_string();
                    let cur_action = session.current_abr_action();
                    status_tx.send_modify(|s| {
                        s.hello_completed = true;
                        s.via_usb_bridge = via_usb;
                        s.transport_kind = tk;
                        s.path_kind = Some(pk);
                        s.bitrate_kbps = if video_paused {
                            0
                        } else {
                            cur_action.target_bitrate_kbps
                        };
                        s.encode_width = Some(enc_w);
                        s.encode_height = Some(enc_h);
                    });

                    info!(
                        "Vela Windows session handshake complete with '{}' ({}x{}, codec={:?}, color={}, profile={}, target={}, device={:?}, usb={})",
                        client_name,
                        enc_w,
                        enc_h,
                        prefer_codec,
                        effective_color.as_wire(),
                        resolved_profile.label(),
                        active_display_id,
                        active_device_name,
                        is_usb_loopback
                    );
                }
                ControlMessage::ClientCapabilities {
                    max_refresh_hz,
                    form_factor,
                    display_placement,
                    supports_hevc_10bit,
                    supports_client_cursor,
                    color_transfer,
                    ..
                } => {
                    platform.set_windows_native_keys(
                        form_factor.eq_ignore_ascii_case("desktop-windows"),
                    );
                    is_agent_client = form_factor.trim().eq_ignore_ascii_case("agent");
                    if is_agent_client && !emergency_stop_mounted {
                        platform.start_emergency_stop_monitor(emergency_stop_tx.clone());
                        emergency_stop_mounted = true;
                    } else if !is_agent_client && emergency_stop_mounted {
                        platform.stop_emergency_stop_monitor();
                        emergency_stop_mounted = false;
                    }
                    if is_agent_client && video_paused {
                        warm_pause_deadline = None;
                        video_handles.stop().await;
                    }
                    let is_interactive_now = desktop_coordinator.state().is_interactive();
                    let prev_desktop_is_hdr = if is_interactive_now {
                        platform.is_active_display_hdr(active_device_name.as_deref())
                    } else {
                        false
                    };
                    let prev_effective_color = effective_video_color_mode(
                        current_color_mode,
                        client_supports_hevc_10bit,
                        client_supports_hdr_pq,
                        prev_desktop_is_hdr,
                    );
                    let prev_profile = resolve_capture_color_profile(
                        current_codec,
                        prev_effective_color,
                        prev_desktop_is_hdr,
                    );
                    client_supports_hevc_10bit = Some(supports_hevc_10bit);
                    client_supports_hdr_pq =
                        client_color_transfer_supports_hdr_pq(color_transfer.as_deref());
                    let hdr_toggled = if has_completed_hello
                        && is_interactive_now
                        && active_target_is_virtual
                    {
                        let plat_hdr = Arc::clone(&platform);
                        let hdr_eligible = session_eligible_for_virtual_display_hdr(
                            current_codec,
                            client_supports_hevc_10bit,
                            client_supports_hdr_pq,
                            current_color_mode,
                        );
                        let color_req = current_color_mode;
                        tokio::task::spawn_blocking(move || {
                            plat_hdr.reconcile_virtual_display_hdr(hdr_eligible, color_req)
                        })
                        .await
                        .unwrap_or(false)
                    } else {
                        false
                    };
                    let mut profile_dirty = false;
                    if max_refresh_hz > 0 {
                        let cap_fps = max_refresh_hz.clamp(30, 120) as u8;
                        if current_target_hz != u16::from(cap_fps) {
                            current_target_hz = u16::from(cap_fps);
                            profile_dirty = true;
                        }
                    }
                    let effective_fps = current_target_hz.clamp(30, 120) as u8;
                    let _ = session.set_abr_caps(ABR_HARD_MAX_KBPS, effective_fps);
                    let synced_action = session.current_abr_action();
                    if let Ok(mut slot) = latest_abr.lock() {
                        *slot = synced_action;
                    }
                    client_cursor_enabled = supports_client_cursor;
                    client_cursor_flag.store(supports_client_cursor, Ordering::Release);
                    if let Some(ctrl) = video_handles.control() {
                        ctrl.set_target_fps(synced_action.target_fps);
                        ctrl.set_hide_cursor(supports_client_cursor);
                        video_handles
                            .sync_live_control(synced_action.target_fps, supports_client_cursor);
                    }
                    let desktop_is_hdr = if is_interactive_now {
                        platform.is_active_display_hdr(active_device_name.as_deref())
                    } else {
                        false
                    };
                    let new_effective_color = effective_video_color_mode(
                        current_color_mode,
                        client_supports_hevc_10bit,
                        client_supports_hdr_pq,
                        desktop_is_hdr,
                    );
                    let new_profile = resolve_capture_color_profile(
                        current_codec,
                        new_effective_color,
                        desktop_is_hdr,
                    );
                    if has_completed_hello
                        && is_interactive_now
                        && (hdr_toggled || new_profile != prev_profile)
                    {
                        warm_pause_deadline = None;
                        let (color_primaries, color_transfer) =
                            display_color_metadata_for_profile(new_profile);
                        session
                            .send_control(&ControlMessage::DisplayChanged {
                                width: current_enc_width,
                                height: current_enc_height,
                                scale: current_enc_scale,
                                orientation: current_enc_orientation,
                                color_primaries,
                                color_transfer,
                            })
                            .await?;
                        if !video_paused {
                            let req = VideoSessionRequest {
                                width: current_enc_width,
                                height: current_enc_height,
                                fps: effective_fps,
                                bitrate_kbps: clamped_latest_abr_bitrate_kbps(&latest_abr),
                                codec: current_codec,
                                hide_cursor: client_cursor_enabled,
                                color_mode: new_effective_color,
                                target_device_name: active_device_name.clone(),
                            };
                            video_handles
                                .restart(
                                    &video_restart_ctx,
                                    req,
                                    current_enc_scale,
                                    new_profile,
                                    if hdr_toggled {
                                        RestartPolicy::Always
                                    } else {
                                        RestartPolicy::IfChanged
                                    },
                                )
                                .await;
                        } else {
                            video_handles.stop().await;
                        }
                    }

                    if !display_placement.trim().is_empty() {
                        let parsed = DisplayPlacement::from_wire(&display_placement);
                        if parsed != current_placement {
                            current_placement = parsed;
                            profile_dirty = true;
                            if is_interactive_now && active_target_is_virtual {
                                let plat_pl = Arc::clone(&platform);
                                if let Ok(Some(res)) = tokio::task::spawn_blocking(move || {
                                    plat_pl.set_display_placement(parsed)
                                })
                                .await
                                    && let Some(dev) = res.device_name()
                                    && !dev.trim().is_empty()
                                {
                                    active_device_name = Some(dev.to_string());
                                    if let Some((ref mut sp, ref mut d)) = vdd_attached_spec {
                                        sp.placement = parsed;
                                        *d = active_device_name.clone();
                                    }
                                    platform.bind_session_display_target(
                                        active_device_name.clone(),
                                        true,
                                    );
                                }
                            }
                        }
                    }
                    if profile_dirty {
                        persist_profile(
                            &profile_store,
                            &active_profile_key,
                            current_placement,
                            current_target_hz,
                            current_color_mode,
                            current_req_scale,
                            desired_display_target.as_deref(),
                        );
                    }

                    if supports_client_cursor {
                        if !video_paused
                            && cursor_pump_task.is_none()
                            && desktop_coordinator.allows_cursor()
                        {
                            restart_cursor_pump(
                                &mut cursor_pump_task,
                                &platform,
                                &session,
                                &desktop_coordinator,
                            );
                        }
                    } else {
                        stop_cursor_pump(&mut cursor_pump_task, &platform);
                    }
                }
                ControlMessage::ProtocolExtensionCapabilities {
                    version,
                    supports_desktop_state_v2,
                    supports_display_geometry_v2,
                } => {
                    let negotiated_ver = version.max(1);
                    session.set_peer_ext_version(negotiated_ver);
                    audio_frame_10ms_flag.store(
                        crate::audio::select_audio_opus_cadence(
                            negotiated_ver,
                            session.can_send_audio_datagram(),
                        )
                        .is_10ms(),
                        Ordering::Release,
                    );
                    if let Ok(mut caps) = peer_ext_caps.lock() {
                        *caps = (
                            negotiated_ver,
                            supports_desktop_state_v2,
                            supports_display_geometry_v2,
                        );
                    }
                    platform.set_logical_delta_mode(supports_display_geometry_v2);
                    if !sent_ext_caps_ack {
                        session
                            .send_control(&ControlMessage::ProtocolExtensionCapabilities {
                                version: PROTOCOL_EXTENSION_VERSION_V5,
                                supports_desktop_state_v2: true,
                                supports_display_geometry_v2: true,
                            })
                            .await?;
                        sent_ext_caps_ack = true;
                    }
                    if version >= PROTOCOL_EXTENSION_VERSION_V5 && !sent_media_caps_v2 {
                        session
                            .send_control(&ControlMessage::MediaCapabilitiesV2 {
                                supports_unlocked_still_overlay: None,
                                color_range: Some("limited".to_string()),
                                media_flags: HOST_MEDIA_CAPABILITIES_V2_FLAGS,
                            })
                            .await?;
                        sent_media_caps_v2 = true;
                    }
                    if supports_desktop_state_v2 {
                        session
                            .send_control(
                                &desktop_coordinator.to_desktop_state_v2_for_version(negotiated_ver),
                            )
                            .await?;
                    }
                    if supports_display_geometry_v2
                        && let Some(geom_store) = platform.shared_display_geometry()
                    {
                        session.send_control(&geom_store.to_wire_message()).await?;
                    }
                    info!(
                        "Negotiated ProtocolExtensionCapabilities: peer_v{version} (ack=v{}), desktop_v2={supports_desktop_state_v2}, geometry_v2={supports_display_geometry_v2}, audio_10ms={}",
                        PROTOCOL_EXTENSION_VERSION_V5,
                        audio_frame_10ms_flag.load(Ordering::Acquire),
                    );
                }
                ControlMessage::MediaCapabilitiesV2 {
                    supports_unlocked_still_overlay,
                    color_range,
                    media_flags,
                } => {
                    // Unlocked idle desktop PNG StillOverlay has been permanently replaced by
                    // in-stream VisionEngine progressive low-QP P-frame refinement; keep field
                    // parsing wire-compatible and ignore any legacy opt-in.
                    let negotiated_flags = media_flags & HOST_MEDIA_CAPABILITIES_V2_FLAGS;
                    session.set_peer_media_flags(negotiated_flags);
                    info!(
                        "Negotiated MediaCapabilitiesV2: unlocked_still={:?} (ignored; progressive P-frame refinement active), color_range={:?}, media_flags=0x{:x}",
                        supports_unlocked_still_overlay, color_range, negotiated_flags
                    );
                }
                ControlMessage::RtcMediaCapabilities {
                    version,
                    max_datagram_bytes,
                    fec_schemes,
                    adaptive_enabled,
                } => {
                    session.set_peer_rtc_capabilities(
                        version,
                        max_datagram_bytes,
                        fec_schemes,
                        adaptive_enabled,
                    );
                    if !sent_rtc_caps {
                        session
                            .send_control(&VelaSession::local_rtc_capabilities())
                            .await?;
                        sent_rtc_caps = true;
                    }
                    push_initial_direct_endpoints_if_capable(
                        &session,
                        host_port,
                        &direct_endpoints_pushed,
                        &direct_endpoints_provider,
                    )
                    .await;
                    info!(
                        "Negotiated peer RtcMediaCapabilities: v{}, max_dgram={}B, fec=0x{:02x}, adaptive={}",
                        version, max_datagram_bytes, fec_schemes, adaptive_enabled
                    );
                }
                ControlMessage::DisplayPlacementControl { placement } => {
                    let parsed = DisplayPlacement::from_wire(&placement);
                    let placement_changed = parsed != current_placement;
                    current_placement = parsed;
                    persist_profile(
                        &profile_store,
                        &active_profile_key,
                        current_placement,
                        current_target_hz,
                        current_color_mode,
                        current_req_scale,
                        desired_display_target.as_deref(),
                    );
                    if placement_changed
                        && desktop_coordinator.state().is_interactive()
                        && active_target_is_virtual
                    {
                        let plat_pl = Arc::clone(&platform);
                        if let Ok(Some(res)) = tokio::task::spawn_blocking(move || {
                            plat_pl.set_display_placement(parsed)
                        })
                        .await
                            && let Some(dev) = res.device_name()
                            && !dev.trim().is_empty()
                        {
                            active_device_name = Some(dev.to_string());
                            if let Some((ref mut sp, ref mut d)) = vdd_attached_spec {
                                sp.placement = parsed;
                                *d = active_device_name.clone();
                            }
                            platform.bind_session_display_target(active_device_name.clone(), true);
                        }
                    }
                }
                ControlMessage::RefreshRateControl { target_hz } => {
                    let cap_fps = target_hz.clamp(30, 120) as u8;
                    current_target_hz = u16::from(cap_fps);
                    let _ = session.set_abr_caps(ABR_HARD_MAX_KBPS, cap_fps);
                    let synced_action = session.current_abr_action();
                    if let Ok(mut slot) = latest_abr.lock() {
                        *slot = synced_action;
                    }
                    persist_profile(
                        &profile_store,
                        &active_profile_key,
                        current_placement,
                        current_target_hz,
                        current_color_mode,
                        current_req_scale,
                        desired_display_target.as_deref(),
                    );
                    if !desktop_coordinator.state().is_interactive() {
                        continue;
                    }

                    let vdd_needs_higher_hz =
                        should_reconfigure_vdd_refresh(active_vdd_hz, current_target_hz);
                    if has_completed_hello
                        && active_target_is_virtual
                        && vdd_needs_higher_hz
                        && (active_device_name.is_some()
                            || platform.active_display_device_name().is_some())
                    {
                        warm_pause_deadline = None;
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
                            let is_actually_virtual = res.is_virtual();
                            if is_actually_virtual {
                                vdd_attached_spec = Some((spec, resolved_dev.clone()));
                            } else {
                                vdd_attached_spec = None;
                            }
                            active_device_name = resolved_dev;
                            active_target_is_virtual = is_actually_virtual;
                            active_vdd_hz = is_actually_virtual.then_some(current_target_hz);
                            has_vdd_flag.store(
                                active_device_name.is_some() && is_actually_virtual,
                                Ordering::Relaxed,
                            );
                            platform.bind_session_display_target(
                                active_device_name.clone(),
                                is_actually_virtual,
                            );
                            if enc_w != current_enc_width || enc_h != current_enc_height {
                                current_enc_width = enc_w;
                                current_enc_height = enc_h;
                                resolution_ladder
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .reset_base(enc_w, enc_h);
                                current_enc_scale = resolved_scale;
                                current_enc_orientation = resolved_orientation;
                                let desktop_is_hdr =
                                    platform.is_active_display_hdr(active_device_name.as_deref());
                                let eff_color = effective_video_color_mode(
                                    current_color_mode,
                                    client_supports_hevc_10bit,
                                    client_supports_hdr_pq,
                                    desktop_is_hdr,
                                );
                                let profile = resolve_capture_color_profile(
                                    current_codec,
                                    eff_color,
                                    desktop_is_hdr,
                                );
                                let (color_primaries, color_transfer) =
                                    display_color_metadata_for_profile(profile);
                                session
                                    .send_control(&ControlMessage::DisplayChanged {
                                        width: enc_w,
                                        height: enc_h,
                                        scale: resolved_scale,
                                        orientation: resolved_orientation,
                                        color_primaries,
                                        color_transfer,
                                    })
                                    .await?;
                            }
                        } else {
                            active_vdd_hz = Some(current_target_hz);
                        }

                        if !video_paused {
                            let target_kbps = clamped_latest_abr_bitrate_kbps(&latest_abr);
                            let desktop_is_hdr =
                                platform.is_active_display_hdr(active_device_name.as_deref());
                            let eff_color = effective_video_color_mode(
                                current_color_mode,
                                client_supports_hevc_10bit,
                                client_supports_hdr_pq,
                                desktop_is_hdr,
                            );
                            let profile = resolve_capture_color_profile(
                                current_codec,
                                eff_color,
                                desktop_is_hdr,
                            );
                            let req = VideoSessionRequest {
                                width: current_enc_width,
                                height: current_enc_height,
                                fps: cap_fps,
                                bitrate_kbps: target_kbps,
                                codec: current_codec,
                                hide_cursor: client_cursor_enabled,
                                color_mode: eff_color,
                                target_device_name: active_device_name.clone(),
                            };
                            video_handles
                                .restart(
                                    &video_restart_ctx,
                                    req,
                                    current_enc_scale,
                                    profile,
                                    RestartPolicy::Always,
                                )
                                .await;
                        }
                    }

                    if let Some(ctrl) = video_handles.control() {
                        ctrl.set_target_fps(synced_action.target_fps);
                        video_handles
                            .sync_live_control(synced_action.target_fps, client_cursor_enabled);
                    }
                }
                ControlMessage::VideoQualityControl { color_mode } => {
                    let parsed = VideoColorMode::from_wire(&color_mode);
                    let (_, abr_max_fps) =
                        session.set_abr_caps(ABR_HARD_MAX_KBPS, session.abr_caps().1);
                    let is_interactive_now = desktop_coordinator.state().is_interactive();
                    let prev_desktop_is_hdr = if is_interactive_now {
                        platform.is_active_display_hdr(active_device_name.as_deref())
                    } else {
                        false
                    };
                    let prev_effective_color = effective_video_color_mode(
                        current_color_mode,
                        client_supports_hevc_10bit,
                        client_supports_hdr_pq,
                        prev_desktop_is_hdr,
                    );
                    let prev_profile = resolve_capture_color_profile(
                        current_codec,
                        prev_effective_color,
                        prev_desktop_is_hdr,
                    );
                    current_color_mode = parsed;
                    persist_profile(
                        &profile_store,
                        &active_profile_key,
                        current_placement,
                        current_target_hz,
                        current_color_mode,
                        current_req_scale,
                        desired_display_target.as_deref(),
                    );
                    if !is_interactive_now {
                        continue;
                    }
                    let hdr_toggled = if active_target_is_virtual {
                        let plat_hdr = Arc::clone(&platform);
                        let hdr_eligible = session_eligible_for_virtual_display_hdr(
                            current_codec,
                            client_supports_hevc_10bit,
                            client_supports_hdr_pq,
                            current_color_mode,
                        );
                        let color_req = current_color_mode;
                        tokio::task::spawn_blocking(move || {
                            plat_hdr.reconcile_virtual_display_hdr(hdr_eligible, color_req)
                        })
                        .await
                        .unwrap_or(false)
                    } else {
                        false
                    };
                    let desktop_is_hdr =
                        platform.is_active_display_hdr(active_device_name.as_deref());
                    let effective_color = effective_video_color_mode(
                        current_color_mode,
                        client_supports_hevc_10bit,
                        client_supports_hdr_pq,
                        desktop_is_hdr,
                    );
                    let profile = resolve_capture_color_profile(
                        current_codec,
                        effective_color,
                        desktop_is_hdr,
                    );
                    let color_changed = hdr_toggled || profile != prev_profile;
                    if color_changed && has_completed_hello {
                        warm_pause_deadline = None;
                        let (color_primaries, color_transfer) =
                            display_color_metadata_for_profile(profile);
                        session
                            .send_control(&ControlMessage::DisplayChanged {
                                width: current_enc_width,
                                height: current_enc_height,
                                scale: current_enc_scale,
                                orientation: current_enc_orientation,
                                color_primaries,
                                color_transfer,
                            })
                            .await?;
                        if !video_paused {
                            let req = VideoSessionRequest {
                                width: current_enc_width,
                                height: current_enc_height,
                                fps: resolve_active_abr_fps(&latest_abr, abr_max_fps),
                                bitrate_kbps: clamped_latest_abr_bitrate_kbps(&latest_abr),
                                codec: current_codec,
                                hide_cursor: client_cursor_enabled,
                                color_mode: effective_color,
                                target_device_name: active_device_name.clone(),
                            };
                            video_handles
                                .restart(
                                    &video_restart_ctx,
                                    req,
                                    current_enc_scale,
                                    profile,
                                    if hdr_toggled {
                                        RestartPolicy::Always
                                    } else {
                                        RestartPolicy::IfChanged
                                    },
                                )
                                .await;
                        } else {
                            video_handles.stop().await;
                        }
                    }
                }
                ControlMessage::Input(event) => {
                    if input_state
                        .lock()
                        .await
                        .handle_input_event(
                            event,
                            &session,
                            &platform,
                            &desktop_coordinator,
                            &last_remote_input_ms,
                        )
                        .await?
                    {
                        let _ = auto_follow_tx.try_send(AutoFollowTrigger::AfterInputDelay);
                    }
                    if !desktop_coordinator.state().is_interactive()
                        && let Some(ref pump) = gdi_pump
                    {
                        pump.notify_input();
                    }
                }
                ControlMessage::SwitchSpace { direction } => {
                    if !desktop_coordinator.allows_normal_input()
                        || platform.is_display_target_missing()
                    {
                        continue;
                    }
                    last_remote_input_ms.store(elapsed_ms(session_start).max(1), Ordering::Relaxed);
                    platform.record_remote_input();
                    platform.switch_space(direction);
                    if desktop_coordinator.allows_normal_input() {
                        let _ = auto_follow_tx.try_send(AutoFollowTrigger::AfterInputDelay);
                    }
                }
                ControlMessage::PinchZoom {
                    scale_delta,
                    x_norm,
                    y_norm,
                } => {
                    if !desktop_coordinator.allows_normal_input()
                        || platform.is_display_target_missing()
                    {
                        continue;
                    }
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
                    let captured_epoch = desktop_coordinator.epoch();
                    if !desktop_coordinator.allows_thumbnails() {
                        session
                            .send_control(&ControlMessage::WindowThumbnailsResponse {
                                thumbnails: Vec::new(),
                            })
                            .await?;
                        continue;
                    }
                    let sess_t = Arc::clone(&session);
                    let plat_t = Arc::clone(&platform);
                    let coord_t = Arc::clone(&desktop_coordinator);
                    window_thumb_flight.request(max_width, max_height, move |req_w, req_h| {
                        let sess_inner = Arc::clone(&sess_t);
                        let plat_inner = Arc::clone(&plat_t);
                        let coord_inner = Arc::clone(&coord_t);
                        async move {
                            let thumbnails = tokio::task::spawn_blocking(move || {
                                plat_inner.capture_window_thumbnails(req_w, req_h)
                            })
                            .await
                            .unwrap_or_default();
                            // Second pre-send epoch verification: drop stale thumbnails on transition.
                            if !coord_inner.can_publish_thumbnails(captured_epoch) {
                                return;
                            }
                            let _ =
                                send_window_thumbnails_or_offload(&sess_inner, thumbnails).await;
                        }
                    });
                }
                ControlMessage::DisplayThumbnailsRequest {
                    max_width,
                    max_height,
                } => {
                    let captured_epoch = desktop_coordinator.epoch();
                    if !desktop_coordinator.allows_thumbnails() {
                        session
                            .send_control(&ControlMessage::DisplayThumbnailsResponse {
                                thumbnails: Vec::new(),
                            })
                            .await?;
                        continue;
                    }
                    let sess_t = Arc::clone(&session);
                    let plat_t = Arc::clone(&platform);
                    let coord_t = Arc::clone(&desktop_coordinator);
                    display_thumb_flight.request(max_width, max_height, move |req_w, req_h| {
                        let sess_inner = Arc::clone(&sess_t);
                        let plat_inner = Arc::clone(&plat_t);
                        let coord_inner = Arc::clone(&coord_t);
                        async move {
                            let thumbnails = tokio::task::spawn_blocking(move || {
                                plat_inner.capture_display_thumbnails(req_w, req_h)
                            })
                            .await
                            .unwrap_or_default();
                            // Second pre-send epoch verification: drop stale display thumbnails.
                            if !coord_inner.can_publish_thumbnails(captured_epoch) {
                                return;
                            }
                            let _ =
                                send_display_thumbnails_or_offload(&sess_inner, thumbnails).await;
                        }
                    });
                }
                ControlMessage::PullWindow { window_id } => {
                    if let Ok(mut suppressed) = suppressed_return_ids.lock() {
                        suppressed.remove(&window_id);
                    }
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
                    if let Ok(mut suppressed) = suppressed_return_ids.lock() {
                        suppressed.insert(window_id);
                    }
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
                    if let Ok(known) = known_window_ids.lock()
                        && let Ok(mut suppressed) = suppressed_return_ids.lock()
                    {
                        for &wid in known.iter() {
                            suppressed.insert(wid);
                        }
                    }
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
                        let my_audio_gen = audio_stream_gen.fetch_add(1, Ordering::AcqRel) + 1;
                        if let Some(task) = audio_pump_task.take() {
                            task.abort();
                        }
                        platform.stop_audio_stream();
                        let use_10ms = crate::audio::select_audio_opus_cadence(
                            session.peer_ext_version(),
                            session.can_send_audio_datagram(),
                        )
                        .is_10ms();
                        audio_frame_10ms_flag.store(use_10ms, Ordering::Release);
                        let (a_tx, mut a_rx) =
                            crate::audio::audio_ring_channel(crate::audio::AUDIO_RING_CAPACITY);
                        platform.start_audio_stream(a_tx, Arc::clone(&audio_frame_10ms_flag));
                        let sess_a = Arc::clone(&session);
                        let audio_kbps_a = Arc::clone(&active_audio_kbps);
                        let audio_gen_a = Arc::clone(&audio_stream_gen);
                        let initial_audio_kbps = active_audio_bitrate_kbps(true, AudioCodec::Opus);
                        audio_kbps_a.store(initial_audio_kbps, Ordering::Release);
                        sess_a.set_audio_bitrate_kbps(initial_audio_kbps);
                        audio_pump_task = Some(tokio::spawn(async move {
                            let mut transcoder = crate::audio::WanAudioTranscoder::default();
                            while let Some(pkt) = a_rx.recv().await {
                                let (wire_hdr, wire_payload) = transcoder
                                    .process_packet_with_cadence(
                                        pkt.header,
                                        pkt.payload,
                                        true,
                                        pkt.frame_10ms,
                                    );
                                let live_kbps = active_audio_bitrate_kbps(true, wire_hdr.codec);
                                if audio_kbps_a.swap(live_kbps, Ordering::AcqRel) != live_kbps {
                                    sess_a.set_audio_bitrate_kbps(live_kbps);
                                }
                                if sess_a
                                    .send_audio_frame_with_cadence(
                                        wire_hdr,
                                        wire_payload,
                                        pkt.frame_10ms,
                                    )
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            if audio_gen_a.load(Ordering::Acquire) == my_audio_gen {
                                audio_kbps_a.store(0, Ordering::Release);
                                sess_a.set_audio_bitrate_kbps(0);
                            }
                        }));
                    } else {
                        audio_stream_gen.fetch_add(1, Ordering::AcqRel);
                        platform.stop_audio_stream();
                        if let Some(task) = audio_pump_task.take() {
                            task.abort();
                        }
                        active_audio_kbps.store(0, Ordering::Release);
                        session.set_audio_bitrate_kbps(0);
                    }
                    status.audio_streaming = enabled;
                    status_tx.send_modify(|s| {
                        s.audio_streaming = enabled;
                    });
                }
                ControlMessage::AudioMicControl { mic_enabled } => {
                    client_mic.set_enabled(mic_enabled);
                }
                ControlMessage::GamepadConnect { slot, kind, name } => {
                    let plat_gp = Arc::clone(&platform);
                    let rumble_tx = gamepad_rumble_tx.clone();
                    let gp_status = tokio::task::spawn_blocking(move || {
                        plat_gp.connect_gamepad(slot, kind, &name, rumble_tx)
                    })
                    .await
                    .unwrap_or_else(|_| GamepadStatusSnapshot {
                        slot,
                        connected: false,
                        driver_ready: platform.gamepad_driver_ready(),
                        kind,
                        message: "虚拟手柄初始化任务异常中断".to_string(),
                    });
                    status.active_gamepads = platform.active_gamepads();
                    let gps = status.active_gamepads.clone();
                    status_tx.send_modify(|s| {
                        s.active_gamepads = gps;
                    });
                    session.send_control(&gp_status.to_control_message()).await?;
                }
                ControlMessage::GamepadDisconnect { slot } => {
                    let plat_gp = Arc::clone(&platform);
                    let gp_status =
                        tokio::task::spawn_blocking(move || plat_gp.disconnect_gamepad(slot))
                            .await
                            .unwrap_or_else(|_| GamepadStatusSnapshot {
                                slot,
                                connected: false,
                                driver_ready: platform.gamepad_driver_ready(),
                                kind: GamepadKind::default(),
                                message: String::new(),
                            });
                    status.active_gamepads = platform.active_gamepads();
                    let gps = status.active_gamepads.clone();
                    status_tx.send_modify(|s| {
                        s.active_gamepads = gps;
                    });
                    session.send_control(&gp_status.to_control_message()).await?;
                }
                ControlMessage::AxInspectRequest { x_norm, y_norm } => {
                    let sess_ax = Arc::clone(&session);
                    let plat_ax = Arc::clone(&platform);
                    tokio::spawn(async move {
                        let (role, title, text, actions) = tokio::task::spawn_blocking(move || {
                            plat_ax.inspect_ax_at(x_norm, y_norm)
                        })
                        .await
                        .unwrap_or_else(|_| {
                            ("Unknown".into(), String::new(), String::new(), Vec::new())
                        });
                        let _ = sess_ax
                            .send_control(&ControlMessage::AxInspectResponse {
                                role,
                                title,
                                text,
                                actions,
                            })
                            .await;
                    });
                }
                ControlMessage::SnapshotRequest {
                    request_id,
                    display_id,
                    window_id,
                    max_width,
                    format,
                } => {
                    let captured_epoch = desktop_coordinator.epoch();
                    if !desktop_coordinator.allows_snapshot() {
                        session
                            .send_control(&ControlMessage::AgentError {
                                request_id,
                                code: "DESKTOP_ISOLATED".into(),
                                message: "snapshot blocked while desktop is isolated or awaiting fresh keyframe".into(),
                                retryable: true,
                            })
                            .await?;
                        continue;
                    }
                    let sess_s = Arc::clone(&session);
                    let plat_s = Arc::clone(&platform);
                    let coord_s = Arc::clone(&desktop_coordinator);
                    tokio::spawn(async move {
                        let res = tokio::task::spawn_blocking(move || {
                            plat_s.capture_snapshot(
                                request_id,
                                display_id.as_deref(),
                                window_id,
                                max_width,
                                format,
                            )
                        })
                        .await;
                        match res {
                            Ok(Ok(still)) => {
                                // Second pre-send epoch verification: drop stale snapshot on transition.
                                if !coord_s.can_publish_snapshot(captured_epoch) {
                                    let _ = sess_s
                                        .send_control(&ControlMessage::AgentError {
                                            request_id,
                                            code: "DESKTOP_EPOCH_CHANGED".into(),
                                            message: "discarded stale-epoch snapshot after desktop transition".into(),
                                            retryable: true,
                                        })
                                        .await;
                                    return;
                                }
                                let _ = sess_s
                                    .send_still_frame(still.header, still.payload)
                                    .await;
                            }
                            Ok(Err((code, message, retryable))) => {
                                let _ = sess_s
                                    .send_control(&ControlMessage::AgentError {
                                        request_id,
                                        code,
                                        message,
                                        retryable,
                                    })
                                    .await;
                            }
                            Err(e) => {
                                let _ = sess_s
                                    .send_control(&ControlMessage::AgentError {
                                        request_id,
                                        code: "CAPTURE_FAILED".into(),
                                        message: format!("snapshot task failed: {e}"),
                                        retryable: true,
                                    })
                                    .await;
                            }
                        }
                    });
                }
                ControlMessage::AxTreeRequest {
                    request_id,
                    display_id,
                    window_id,
                    max_depth,
                    max_nodes,
                } => {
                    let sess_t = Arc::clone(&session);
                    let plat_t = Arc::clone(&platform);
                    tokio::spawn(async move {
                        let res = tokio::task::spawn_blocking(move || {
                            plat_t.capture_ax_tree(
                                display_id.as_deref(),
                                window_id,
                                max_depth,
                                max_nodes,
                            )
                        })
                        .await;
                        match res {
                            Ok(Ok(tree)) => {
                                let _ = sess_t
                                    .send_control(&ControlMessage::AxTreeResponse {
                                        request_id,
                                        generation: tree.generation,
                                        window_id: tree.window_id,
                                        truncated: tree.truncated,
                                        elapsed_ms: tree.elapsed_ms,
                                        elements: tree.elements,
                                    })
                                    .await;
                            }
                            Ok(Err((code, message, retryable))) => {
                                let _ = sess_t
                                    .send_control(&ControlMessage::AgentError {
                                        request_id,
                                        code,
                                        message,
                                        retryable,
                                    })
                                    .await;
                            }
                            Err(e) => {
                                let _ = sess_t
                                    .send_control(&ControlMessage::AgentError {
                                        request_id,
                                        code: "CAPTURE_FAILED".into(),
                                        message: format!("UIA tree task failed: {e}"),
                                        retryable: true,
                                    })
                                    .await;
                            }
                        }
                    });
                }
                ControlMessage::AxActionRequest {
                    request_id,
                    token,
                    action,
                    text,
                } => {
                    let sess_a = Arc::clone(&session);
                    let plat_a = Arc::clone(&platform);
                    let plat_record = Arc::clone(&platform);
                    tokio::spawn(async move {
                        let out = tokio::task::spawn_blocking(move || {
                            plat_a.perform_ax_action(&token, &action, text.as_deref())
                        })
                        .await
                        .unwrap_or_else(|e| crate::ax_tree::WinAxActionOutcome {
                            ok: false,
                            error_code: Some("NOT_SUPPORTED".into()),
                            message: format!("UIA action task failed: {e}"),
                            retryable: true,
                        });
                        if out.ok {
                            plat_record.record_remote_input();
                        }
                        let _ = sess_a
                            .send_control(&ControlMessage::AxActionResponse {
                                request_id,
                                ok: out.ok,
                                error_code: out.error_code,
                                message: out.message,
                                retryable: out.retryable,
                            })
                            .await;
                    });
                }
                ControlMessage::GuideOverlay { annotations, clear } => {
                    info!(
                        "GuideOverlay received (clear={}, annotations={})",
                        clear,
                        annotations.len()
                    );
                    platform.show_guide_overlay(&annotations, clear);
                }
                ControlMessage::WindowLocationsRequest {
                    request_id,
                    app_filter,
                } => {
                    let plat_w = Arc::clone(&platform);
                    let entries = tokio::task::spawn_blocking(move || {
                        plat_w.list_window_locations(app_filter.as_deref())
                    })
                    .await
                    .unwrap_or_default();
                    session
                        .send_control(&ControlMessage::WindowLocationsResponse {
                            request_id,
                            windows: entries,
                        })
                        .await?;
                }
                ControlMessage::MoveWindowToDisplay {
                    request_id,
                    window_id,
                    target_display,
                    fit_to_display,
                } => {
                    let plat_m = Arc::clone(&platform);
                    let result = tokio::task::spawn_blocking(move || {
                        plat_m.move_window_to_display(window_id, &target_display, fit_to_display)
                    })
                    .await;
                    let response = match result {
                        Ok(Ok(outcome)) => ControlMessage::AxActionResponse {
                            request_id,
                            ok: true,
                            error_code: None,
                            message: outcome.to_ax_message_json(),
                            retryable: false,
                        },
                        Ok(Err((code, message, retryable))) => ControlMessage::AxActionResponse {
                            request_id,
                            ok: false,
                            error_code: Some(code),
                            message,
                            retryable,
                        },
                        Err(err) => ControlMessage::AxActionResponse {
                            request_id,
                            ok: false,
                            error_code: Some("INTERNAL_ERROR".into()),
                            message: format!("MoveWindowToDisplay join failed: {err}"),
                            retryable: true,
                        },
                    };
                    session.send_control(&response).await?;
                }
                ControlMessage::LiveSessionControl { active, .. } => {
                    client_mic.set_live_sink(None);
                    if active {
                        let event_json = serde_json::json!({
                            "type": "error",
                            "code": "FEATURE_UNAVAILABLE",
                            "message": "Vela Live requires Vela-Pro."
                        })
                        .to_string();
                        let _ = session
                            .send_control(&ControlMessage::LiveSessionEvent { event_json })
                            .await;
                    }
                }
                ControlMessage::LiveSessionEvent { .. }
                | ControlMessage::WindowLocationsResponse { .. } => {}
                ControlMessage::ClientMediaTelemetry {
                    ndk_decoder_active,
                    ultra_low_latency_active,
                    feeder_queue_depth,
                    playout_delay_ms_x10,
                    decode_time_us_p95,
                    rendered_fps,
                    aaudio_direct_bound,
                    aaudio_exclusive,
                    aaudio_ring_ms_x10,
                    aaudio_underruns,
                    pointer_delta_dgram_sent,
                    pointer_delta_stream_sent,
                } => {
                    info!(
                        "[client-telemetry] ndk={ndk_decoder_active} ull={ultra_low_latency_active} feeder_q={feeder_queue_depth} playout={:.1}ms dec_p95={decode_time_us_p95}us fps={rendered_fps} aaudio_direct={aaudio_direct_bound} aaudio_excl={aaudio_exclusive} aaudio_ring={:.1}ms aaudio_underruns={aaudio_underruns} ptr_dgram={pointer_delta_dgram_sent} ptr_stream={pointer_delta_stream_sent}",
                        f64::from(playout_delay_ms_x10) / 10.0,
                        f64::from(aaudio_ring_ms_x10) / 10.0,
                    );
                }
                ControlMessage::RequestKeyframe => {
                    let rtt = session.rtt();
                    if keyframe_req_dedup.should_accept(Instant::now(), rtt) {
                        if let Some(ctrl) = video_handles.control() {
                            ctrl.request_keyframe();
                        }
                        if !desktop_coordinator.state().is_interactive()
                            && let Some(ref pump) = gdi_pump
                        {
                            pump.force_refresh();
                        }
                    } else {
                        tracing::debug!(
                            "Suppressed duplicate RequestKeyframe within {}ms cooldown",
                            compute_keyframe_request_cooldown(rtt).as_millis()
                        );
                    }
                }
                ControlMessage::UnlockSessionRequest {
                    request_id,
                    username,
                    secret,
                    auto_submit,
                } => {
                    // CRITICAL: Wrap secret in Zeroizing immediately and NEVER log it!
                    let secret = zeroize::Zeroizing::new(secret);
                    info!(
                        "UnlockSessionRequest #{request_id} received (has_username={}, auto_submit={auto_submit}, state={:?})",
                        !username.trim().is_empty(),
                        desktop_coordinator.state()
                    );
                    if !desktop_coordinator.allows_winlogon_unlock_input() {
                        let (code, message) =
                            if !desktop_coordinator.capabilities().can_switch_desktop {
                                (
                                    "UNSUPPORTED_NO_SERVICE",
                                    "Windows host requires VelaHostService (LocalSystem) privileges to unlock Winlogon",
                                )
                            } else if desktop_coordinator.state().is_legacy_screen_locked() {
                                let plat_d = Arc::clone(&platform);
                                tokio::task::spawn_blocking(move || {
                                    if plat_d.dismiss_lock_app_curtain_if_needed() {
                                        plat_d.wake_lock_monitor();
                                    }
                                });
                                (
                                    "WINLOGON_NOT_READY",
                                    "Windows is locked. Use Ctrl+Alt+Del to open the sign-in screen.",
                                )
                            } else {
                                (
                                    "HOST_NOT_LOCKED",
                                    "Windows host desktop is not in PreLogon or Locked state",
                                )
                            };
                        session
                            .send_control(&ControlMessage::UnlockSessionResponse {
                                request_id,
                                accepted: false,
                                error_code: Some(code.to_string()),
                                message: message.to_string(),
                            })
                            .await?;
                        continue;
                    }
                    if secret.is_empty() && !auto_submit {
                        session
                            .send_control(&ControlMessage::UnlockSessionResponse {
                                request_id,
                                accepted: false,
                                error_code: Some("EMPTY_SECRET".to_string()),
                                message: "Unlock password or PIN must not be empty".to_string(),
                            })
                            .await?;
                        continue;
                    }
                    let (wake_curtain_first, unlock_res) = {
                        let st = input_state.lock().await;
                        let wake = st.should_wake_lock_curtain_now();
                        let res = st.spawn_winlogon_unlock_attempt(
                            secret,
                            wake,
                            auto_submit,
                            true,
                            &platform,
                            &last_remote_input_ms,
                        );
                        (wake, res)
                    };
                    let _ = wake_curtain_first;
                    match unlock_res {
                        Ok(()) => {
                            session
                                .send_control(&ControlMessage::UnlockSessionResponse {
                                    request_id,
                                    accepted: true,
                                    error_code: None,
                                    message: String::new(),
                                })
                                .await?;
                        }
                        Err(code) => {
                            session
                                .send_control(&ControlMessage::UnlockSessionResponse {
                                    request_id,
                                    accepted: false,
                                    error_code: Some(code.to_string()),
                                    message: "Failed to launch Winlogon unlock worker".to_string(),
                                })
                                .await?;
                        }
                    }
                }
                ControlMessage::SetOrientation {
                    orientation,
                    width,
                    height,
                    scale,
                } => {
                    info!(
                        "SetOrientation received: orientation={:?} req={}x{} scale={} active_is_virtual={} target={:?} video_paused={}",
                        orientation,
                        width,
                        height,
                        scale,
                        active_target_is_virtual,
                        desired_display_target,
                        video_paused
                    );
                    current_req_width = width;
                    current_req_height = height;
                    current_req_scale = scale.clamp(1, 3);
                    current_req_orientation = orientation;
                    persist_profile(
                        &profile_store,
                        &active_profile_key,
                        current_placement,
                        current_target_hz,
                        current_color_mode,
                        current_req_scale,
                        desired_display_target.as_deref(),
                    );
                    if !desktop_coordinator.state().is_interactive() {
                        // Save desired VDD dimensions/orientation for auto-restore on `-> Interactive`,
                        // keep display strictly on Primary `(0, 0)`, and acknowledge Primary geometry.
                        session
                            .send_control(&ControlMessage::DisplayChanged {
                                width: current_enc_width,
                                height: current_enc_height,
                                scale: current_enc_scale,
                                orientation: current_enc_orientation,
                                color_primaries: Some("bt709".to_string()),
                                color_transfer: Some("sdr".to_string()),
                            })
                            .await?;
                        continue;
                    }

                    if !active_target_is_virtual {
                        // Physical display mode: NEVER spawn a virtual display or mutate physical
                        // resolution/DPI. Refresh native physical monitor geometry and report its
                        // actual DisplayChanged.
                        let target_key = desired_display_target
                            .as_deref()
                            .unwrap_or(active_display_id.as_str())
                            .to_string();
                        let plat_enum = Arc::clone(&platform);
                        let monitors = tokio::task::spawn_blocking(move || {
                            plat_enum.enumerate_displays()
                        })
                        .await
                        .unwrap_or_default();
                        let disp = platform.display_status();
                        let (enc_w, enc_h, resolved_scale, resolved_orientation, resolved_dev, eid) =
                            resolve_physical_target_geometry(&target_key, &monitors, &disp);
                        let geom_changed = enc_w != current_enc_width
                            || enc_h != current_enc_height
                            || resolved_dev != active_device_name;
                        current_enc_width = enc_w;
                        current_enc_height = enc_h;
                        resolution_ladder
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .reset_base(enc_w, enc_h);
                        keyframe_req_dedup.reset();
                        current_enc_scale = resolved_scale;
                        video_handles.set_display_scale(resolved_scale);
                        current_enc_orientation = resolved_orientation;
                        active_device_name = resolved_dev;
                        active_display_id = eid;
                        active_display_is_virtual.store(
                            active_display_id.eq_ignore_ascii_case("virtual"),
                            Ordering::Release,
                        );
                        has_vdd_flag.store(false, Ordering::Relaxed);
                        platform.bind_session_display_target(active_device_name.clone(), false);

                        let desktop_is_hdr =
                            platform.is_active_display_hdr(active_device_name.as_deref());
                        let effective_color = effective_video_color_mode(
                            current_color_mode,
                            client_supports_hevc_10bit,
                            client_supports_hdr_pq,
                            desktop_is_hdr,
                        );
                        let profile = resolve_capture_color_profile(
                            current_codec,
                            effective_color,
                            desktop_is_hdr,
                        );
                        let (color_primaries, color_transfer) =
                            display_color_metadata_for_profile(profile);
                        session
                            .send_control(&ControlMessage::DisplayChanged {
                                width: enc_w,
                                height: enc_h,
                                scale: resolved_scale,
                                orientation: resolved_orientation,
                                color_primaries,
                                color_transfer,
                            })
                            .await?;

                        if has_completed_hello {
                            if geom_changed {
                                warm_pause_deadline = None;
                                video_handles.stop().await;
                            }
                            if !video_paused {
                                if geom_changed || video_handles.control().is_none() {
                                    let abr_max_fps = session.abr_caps().1;
                                    let req = VideoSessionRequest {
                                        width: enc_w,
                                        height: enc_h,
                                        fps: resolve_active_abr_fps(&latest_abr, abr_max_fps),
                                        bitrate_kbps: clamped_latest_abr_bitrate_kbps(&latest_abr),
                                        codec: current_codec,
                                        hide_cursor: client_cursor_enabled,
                                        color_mode: effective_color,
                                        target_device_name: active_device_name.clone(),
                                    };
                                    video_handles
                                        .restart(
                                            &video_restart_ctx,
                                            req,
                                            resolved_scale,
                                            profile,
                                            RestartPolicy::Always,
                                        )
                                        .await;
                                } else if let Some(ctrl) = video_handles.control() {
                                    ctrl.request_keyframe();
                                }
                            }
                        }
                    } else {
                        if has_completed_hello {
                            warm_pause_deadline = None;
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
                        let is_actually_virtual = match vdd_res.as_ref() {
                            Some(res) => res.is_virtual(),
                            None => disp.has_virtual_display && resolved_dev.is_some(),
                        };
                        if is_actually_virtual {
                            vdd_attached_spec = Some((spec, resolved_dev.clone()));
                        } else {
                            vdd_attached_spec = None;
                        }
                        match vdd_res.as_ref() {
                            Some(VirtualDisplayResult::FallbackPhysical {
                                driver_detected,
                                reason,
                                ..
                            }) => {
                                warn!(
                                    "SetOrientation virtual display fallback to physical: driver={:?} resolved={}x{} dev={:?} reason={}",
                                    driver_detected, enc_w, enc_h, resolved_dev, reason
                                );
                            }
                            _ => {
                                info!(
                                    "SetOrientation resolved: {}x{} scale={}x orient={:?} dev={:?} is_virtual={}",
                                    enc_w,
                                    enc_h,
                                    resolved_scale,
                                    resolved_orientation,
                                    resolved_dev,
                                    is_actually_virtual
                                );
                            }
                        }
                        let was_virtual_before = active_target_is_virtual;
                        current_enc_width = enc_w;
                        current_enc_height = enc_h;
                        resolution_ladder
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .reset_base(enc_w, enc_h);
                        keyframe_req_dedup.reset();
                        current_enc_scale = resolved_scale;
                        video_handles.set_display_scale(resolved_scale);
                        current_enc_orientation = resolved_orientation;
                        active_device_name = resolved_dev;
                        active_target_is_virtual = is_actually_virtual;
                        active_vdd_hz = is_actually_virtual.then_some(current_target_hz);
                        has_vdd_flag.store(
                            active_device_name.is_some() && is_actually_virtual,
                            Ordering::Relaxed,
                        );
                        platform.bind_session_display_target(
                            active_device_name.clone(),
                            is_actually_virtual,
                        );
                        platform.refresh_shared_geometry(
                            desktop_coordinator.epoch(),
                            active_device_name
                                .as_deref()
                                .map(|dev| (dev, current_enc_width, current_enc_height)),
                        );
                        if is_actually_virtual != was_virtual_before {
                            active_display_id = if is_actually_virtual {
                                "virtual".to_string()
                            } else {
                                let monitors = platform.enumerate_displays();
                                display_id_for_device(&monitors, active_device_name.as_deref())
                            };
                            active_display_is_virtual.store(
                                active_display_id.eq_ignore_ascii_case("virtual"),
                                Ordering::Release,
                            );
                        }

                        let desktop_is_hdr =
                            platform.is_active_display_hdr(active_device_name.as_deref());
                        let effective_color = effective_video_color_mode(
                            current_color_mode,
                            client_supports_hevc_10bit,
                            client_supports_hdr_pq,
                            desktop_is_hdr,
                        );
                        let profile = resolve_capture_color_profile(
                            current_codec,
                            effective_color,
                            desktop_is_hdr,
                        );
                        let (color_primaries, color_transfer) =
                            display_color_metadata_for_profile(profile);
                        session
                            .send_control(&ControlMessage::DisplayChanged {
                                width: enc_w,
                                height: enc_h,
                                scale: resolved_scale,
                                orientation: resolved_orientation,
                                color_primaries,
                                color_transfer,
                            })
                            .await?;
                        if is_actually_virtual != was_virtual_before {
                            let displays_msg = build_session_displays_update(
                                &platform,
                                &active_display_id,
                                active_target_is_virtual,
                                current_req_width,
                                current_req_height,
                                current_req_scale,
                                current_req_orientation,
                                current_enc_width,
                                current_enc_height,
                                current_enc_scale,
                            );
                            session.send_control(&displays_msg).await?;
                        }
                        if peer_ext_caps.lock().map(|g| g.2).unwrap_or(false)
                            && let Some(geom_store) = platform.shared_display_geometry()
                        {
                            session.send_control(&geom_store.to_wire_message()).await?;
                        }

                        if has_completed_hello && !video_paused {
                            let abr_max_fps = session.abr_caps().1;
                            let req = VideoSessionRequest {
                                width: enc_w,
                                height: enc_h,
                                fps: resolve_active_abr_fps(&latest_abr, abr_max_fps),
                                bitrate_kbps: clamped_latest_abr_bitrate_kbps(&latest_abr),
                                codec: current_codec,
                                hide_cursor: client_cursor_enabled,
                                color_mode: effective_color,
                                target_device_name: active_device_name.clone(),
                            };
                            video_handles
                                .restart(
                                    &video_restart_ctx,
                                    req,
                                    resolved_scale,
                                    profile,
                                    RestartPolicy::Always,
                                )
                                .await;
                        }

                        if desktop_coordinator.allows_normal_input() {
                            platform.inject_input_with_policy(
                                &InputEvent::PointerMove {
                                    x_norm: 0.5,
                                    y_norm: 0.5,
                                },
                                DesktopSwitchPolicy::DefaultOnly,
                            );
                        }
                    }
                }
                ControlMessage::DisplayTargetControl { target } => {
                    let Some(sanitized_target) = sanitize_display_target(&target) else {
                        warn!("Ignoring invalid DisplayTargetControl target '{}'", target);
                        continue;
                    };
                    let Some(parsed_target) = parse_display_target(&sanitized_target) else {
                        continue;
                    };

                    desired_display_target = Some(sanitized_target.clone());
                    if !from_agent_follow {
                        persist_profile(
                            &profile_store,
                            &active_profile_key,
                            current_placement,
                            current_target_hz,
                            current_color_mode,
                            current_req_scale,
                            desired_display_target.as_deref(),
                        );
                    }
                    if !has_completed_hello {
                        continue;
                    }
                    if !desktop_coordinator.state().is_interactive() {
                        // Save desired target for auto-restore on `-> Interactive`; keep live
                        // non-interactive capture & geometry strictly on Primary `(0, 0)`.
                        let plat_prim = Arc::clone(&platform);
                        let epoch_prim = desktop_coordinator.epoch();
                        let (_, _, _, _, _, displays_msg) = tokio::task::spawn_blocking(move || {
                            bind_non_interactive_primary_display(&plat_prim, epoch_prim)
                        })
                        .await
                        .unwrap_or_else(|_| {
                            bind_non_interactive_primary_display(&platform, epoch_prim)
                        });
                        session.send_control(&displays_msg).await?;
                        continue;
                    }

                    // CRITICAL: Always stop active capture and clear warm-pause grace before mutating display target or VDD.
                    warm_pause_deadline = None;
                    video_handles.stop().await;

                    match parsed_target {
                        DisplayTargetRequest::Primary | DisplayTargetRequest::Physical(_) => {
                            info!(
                                "DisplayTargetControl switching to physical target '{}' (was_virtual={})",
                                sanitized_target, active_target_is_virtual
                            );
                            if active_target_is_virtual || has_vdd_flag.load(Ordering::Relaxed) {
                                vdd_attached_spec = None;
                                let plat_teardown = Arc::clone(&platform);
                                let _ = tokio::task::spawn_blocking(move || {
                                    // Evacuate stranded windows off the virtual display asynchronously
                                    // while VDD bounds are still active, then restore VDD settings
                                    // WITHOUT detaching it mid-session (disconnect will still detach
                                    // cleanly) so switching displays never disconnects the virtual
                                    // display or triggers a disruptive topology reset.
                                    let evacuated =
                                        plat_teardown.evacuate_virtual_display_windows();
                                    if evacuated > 0 {
                                        info!(
                                            "Evacuated {evacuated} stranded window(s) from virtual display before switching to physical monitor"
                                        );
                                    }
                                    plat_teardown.restore_virtual_display_without_detach();
                                    plat_teardown.return_all_windows();
                                })
                                .await;
                            }

                            let plat_enum = Arc::clone(&platform);
                            let monitors = tokio::task::spawn_blocking(move || {
                                plat_enum.enumerate_displays()
                            })
                            .await
                            .unwrap_or_default();
                            let disp = platform.display_status();
                            let (enc_w, enc_h, resolved_scale, resolved_orientation, resolved_dev, eid) =
                                resolve_physical_target_geometry(
                                    &sanitized_target,
                                    &monitors,
                                    &disp,
                                );
                            if let Some(msg) = physical_low_refresh_warning(
                                &monitors,
                                resolved_dev.as_deref(),
                                false,
                            ) {
                                warn!("[vela-win-display] {msg}");
                            }
                            current_enc_width = enc_w;
                            current_enc_height = enc_h;
                            resolution_ladder
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .reset_base(enc_w, enc_h);
                            keyframe_req_dedup.reset();
                            current_enc_scale = resolved_scale;
                            current_enc_orientation = resolved_orientation;
                            active_device_name = resolved_dev;
                            active_target_is_virtual = false;
                            active_vdd_hz = None;
                            active_display_id = eid;
                            active_display_is_virtual.store(
                                active_display_id.eq_ignore_ascii_case("virtual"),
                                Ordering::Release,
                            );
                            has_vdd_flag.store(false, Ordering::Relaxed);
                            platform.bind_session_display_target(active_device_name.clone(), false);
                        }
                        DisplayTargetRequest::Virtual => {
                            platform.bind_session_display_target(None, true);
                            let req_w = if current_req_width == 0 {
                                1920
                            } else {
                                current_req_width
                            };
                            let req_h = if current_req_height == 0 {
                                1080
                            } else {
                                current_req_height
                            };
                            let spec = VirtualDisplaySpec {
                                width: req_w,
                                height: req_h,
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

                            let disp = platform.display_status();
                            let fallback_dev = platform.active_display_device_name();
                            let (enc_w, enc_h, resolved_scale, resolved_orientation, resolved_dev) =
                                resolve_display_geometry(
                                    vdd_res.as_ref(),
                                    &disp,
                                    fallback_dev,
                                    req_w,
                                    req_h,
                                );
                            let is_actually_virtual = match vdd_res.as_ref() {
                                Some(res) => res.is_virtual(),
                                None => disp.has_virtual_display && resolved_dev.is_some(),
                            };
                            if is_actually_virtual {
                                vdd_attached_spec = Some((spec, resolved_dev.clone()));
                            } else {
                                vdd_attached_spec = None;
                            }
                            current_enc_width = enc_w;
                            current_enc_height = enc_h;
                            resolution_ladder
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .reset_base(enc_w, enc_h);
                            keyframe_req_dedup.reset();
                            current_enc_scale = resolved_scale;
                            current_enc_orientation = resolved_orientation;
                            active_device_name = resolved_dev;
                            active_target_is_virtual = is_actually_virtual;
                            active_vdd_hz = is_actually_virtual.then_some(current_target_hz);
                            has_vdd_flag.store(
                                active_device_name.is_some() && is_actually_virtual,
                                Ordering::Relaxed,
                            );
                            platform.bind_session_display_target(
                                active_device_name.clone(),
                                is_actually_virtual,
                            );
                            active_display_id = if is_actually_virtual {
                                "virtual".to_string()
                            } else {
                                let monitors = platform.enumerate_displays();
                                display_id_for_device(&monitors, active_device_name.as_deref())
                            };
                            active_display_is_virtual.store(
                                active_display_id.eq_ignore_ascii_case("virtual"),
                                Ordering::Release,
                            );
                        }
                    }

                    platform.refresh_shared_geometry(
                        desktop_coordinator.epoch(),
                        active_device_name
                            .as_deref()
                            .map(|dev| (dev, current_enc_width, current_enc_height)),
                    );

                    if active_target_is_virtual {
                        let plat_hdr = Arc::clone(&platform);
                        let hdr_eligible = session_eligible_for_virtual_display_hdr(
                            current_codec,
                            client_supports_hevc_10bit,
                            client_supports_hdr_pq,
                            current_color_mode,
                        );
                        let color_req = current_color_mode;
                        let _ = tokio::task::spawn_blocking(move || {
                            plat_hdr.reconcile_virtual_display_hdr(hdr_eligible, color_req)
                        })
                        .await;
                    }

                    let desktop_is_hdr =
                        platform.is_active_display_hdr(active_device_name.as_deref());
                    let effective_color = effective_video_color_mode(
                        current_color_mode,
                        client_supports_hevc_10bit,
                        client_supports_hdr_pq,
                        desktop_is_hdr,
                    );
                    let profile = resolve_capture_color_profile(
                        current_codec,
                        effective_color,
                        desktop_is_hdr,
                    );
                    let (color_primaries, color_transfer) =
                        display_color_metadata_for_profile(profile);
                    session
                        .send_control(&ControlMessage::DisplayChanged {
                            width: current_enc_width,
                            height: current_enc_height,
                            scale: current_enc_scale,
                            orientation: current_enc_orientation,
                            color_primaries,
                            color_transfer,
                        })
                        .await?;

                    let displays_msg = build_session_displays_update(
                        &platform,
                        &active_display_id,
                        active_target_is_virtual,
                        current_req_width,
                        current_req_height,
                        current_req_scale,
                        current_req_orientation,
                        current_enc_width,
                        current_enc_height,
                        current_enc_scale,
                    );
                    session.send_control(&displays_msg).await?;
                    if peer_ext_caps.lock().map(|g| g.2).unwrap_or(false)
                        && let Some(geom_store) = platform.shared_display_geometry()
                    {
                        session.send_control(&geom_store.to_wire_message()).await?;
                    }

                    if client_cursor_enabled && !video_paused {
                        restart_cursor_pump(
                            &mut cursor_pump_task,
                            &platform,
                            &session,
                            &desktop_coordinator,
                        );
                    }

                    if !video_paused {
                        let abr_max_fps = session.abr_caps().1;
                        let req = VideoSessionRequest {
                            width: current_enc_width,
                            height: current_enc_height,
                            fps: resolve_active_abr_fps(&latest_abr, abr_max_fps),
                            bitrate_kbps: clamped_latest_abr_bitrate_kbps(&latest_abr),
                            codec: current_codec,
                            hide_cursor: client_cursor_enabled,
                            color_mode: effective_color,
                            target_device_name: active_device_name.clone(),
                        };
                        video_handles
                            .restart(
                                &video_restart_ctx,
                                req,
                                current_enc_scale,
                                profile,
                                RestartPolicy::Always,
                            )
                            .await;
                    }

                    if desktop_coordinator.allows_normal_input() {
                        platform.inject_input_with_policy(
                            &InputEvent::PointerMove {
                                x_norm: 0.5,
                                y_norm: 0.5,
                            },
                            DesktopSwitchPolicy::DefaultOnly,
                        );
                    }
                }
                ControlMessage::VideoStreamControl { paused } => {
                    if paused {
                        video_paused = true;
                        video_paused_flag.store(true, Ordering::Release);
                        stop_cursor_pump(&mut cursor_pump_task, &platform);
                        if is_agent_client {
                            warm_pause_deadline = None;
                            video_handles.stop().await;
                        } else if let Some(ctrl) = video_handles.control() {
                            ctrl.set_paused(true);
                            warm_pause_deadline =
                                Some(tokio::time::Instant::now() + warm_pause_grace);
                        } else {
                            warm_pause_deadline = None;
                        }
                        status.bitrate_kbps = 0;
                        status_tx.send_modify(|s| {
                            s.bitrate_kbps = 0;
                        });
                    } else {
                        warm_pause_deadline = None;
                        video_paused = false;
                        keyframe_req_dedup.reset();
                        video_paused_flag.store(false, Ordering::Release);
                        let action = *latest_abr.lock().unwrap_or_else(|e| e.into_inner());
                        let resume_kbps = action.target_bitrate_kbps.max(800);
                        status.bitrate_kbps = resume_kbps;
                        status_tx.send_modify(|s| {
                            s.bitrate_kbps = resume_kbps;
                        });

                        if has_completed_hello {
                            if client_cursor_enabled
                                && cursor_pump_task.is_none()
                                && desktop_coordinator.allows_cursor()
                            {
                                restart_cursor_pump(
                                    &mut cursor_pump_task,
                                    &platform,
                                    &session,
                                    &desktop_coordinator,
                                );
                            }
                            if desktop_coordinator.state().is_interactive() {
                                let abr_max_fps = session.abr_caps().1;
                                let resume_fps = resolve_active_abr_fps(&latest_abr, abr_max_fps);
                                if let Some(ctrl) = video_handles.control() {
                                    ctrl.set_target_fps(resume_fps);
                                    ctrl.set_target_bitrate_kbps(resume_kbps);
                                    ctrl.set_hide_cursor(client_cursor_enabled);
                                    ctrl.request_keyframe();
                                    ctrl.set_paused(false);
                                } else {
                                    let desktop_is_hdr = platform
                                        .is_active_display_hdr(active_device_name.as_deref());
                                    let effective_color = effective_video_color_mode(
                                        current_color_mode,
                                        client_supports_hevc_10bit,
                                        client_supports_hdr_pq,
                                        desktop_is_hdr,
                                    );
                                    let profile = resolve_capture_color_profile(
                                        current_codec,
                                        effective_color,
                                        desktop_is_hdr,
                                    );
                                    let req = VideoSessionRequest {
                                        width: current_enc_width,
                                        height: current_enc_height,
                                        fps: resume_fps,
                                        bitrate_kbps: resume_kbps,
                                        codec: current_codec,
                                        hide_cursor: client_cursor_enabled,
                                        color_mode: effective_color,
                                        target_device_name: active_device_name.clone(),
                                    };
                                    video_handles
                                        .restart(
                                            &video_restart_ctx,
                                            req,
                                            current_enc_scale,
                                            profile,
                                            RestartPolicy::Always,
                                        )
                                        .await;
                                }
                            } else if let Some(ref pump) = gdi_pump {
                                pump.force_refresh();
                            }
                        }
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
                    let response = pending_offers.response_for_offer(
                        transfer_id,
                        PendingFileOffer {
                            filename: safe_name,
                            size_bytes,
                            expected_sha256: sha256_hex.trim().to_ascii_lowercase(),
                        },
                        &platform.downloads_dir(),
                    );
                    session.send_control(&response).await?;
                }
                ControlMessage::FileProgress { transfer_id, error, .. } if !error.is_empty() => {
                    pending_offers.remove(transfer_id);
                }
                ControlMessage::Ping { ts_us } => {
                    let ping_start = Instant::now();
                    let rtt = session.rtt();
                    let rtt_us = rtt.as_micros().min(u32::MAX as u128) as u32;
                    let rtt_ms_honest = if rtt.is_zero() {
                        0
                    } else {
                        (rtt_us / 1000).max(1)
                    };
                    let action = *latest_abr.lock().unwrap_or_else(|e| e.into_inner());
                    status.rtt_ms = rtt_ms_honest;
                    status.bitrate_kbps = if video_paused {
                        0
                    } else {
                        action.target_bitrate_kbps
                    };
                    let live_path = session.path_identity();
                    status.via_usb_bridge = live_path.is_usb_bridge;
                    status.transport_kind =
                        coarse_transport_kind_for_identity(live_path).to_string();
                    if has_completed_hello {
                        status.protocol_data_seen = true;
                    }
                    let via_usb = status.via_usb_bridge;
                    let tk = status.transport_kind.clone();
                    let pk = live_path.kind.as_wire().to_string();
                    let pds = status.protocol_data_seen;
                    let br = status.bitrate_kbps;
                    status_tx.send_modify(|s| {
                        s.rtt_ms = rtt_ms_honest;
                        s.bitrate_kbps = br;
                        s.via_usb_bridge = via_usb;
                        s.transport_kind = tk;
                        s.path_kind = Some(pk);
                        s.protocol_data_seen = pds;
                    });
                    if let Some(ctrl) = video_handles.control() {
                        ctrl.set_target_bitrate_kbps(action.target_bitrate_kbps);
                        ctrl.set_target_fps(action.target_fps);
                    }
                    session
                        .send_control(&ControlMessage::Pong {
                            ts_us,
                            rtt_us,
                            fps: if video_paused { 0 } else { action.target_fps },
                            bitrate_kbps: if video_paused {
                                0
                            } else {
                                action.target_bitrate_kbps
                            },
                        })
                        .await?;
                    if let Some(ref t) = telemetry
                        && t.is_enabled()
                    {
                        t.set_target_hz(u16::from(action.target_fps));
                        t.record_rtt_us(u64::from(rtt_us));
                        t.record_ping_processing_us(
                            ping_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64,
                        );
                    }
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
    // Immediately cancel any in-flight Winlogon unlock typing thread bound to this session.
    input_state.lock().await.cancel_session_unlock();
    client_mic.set_live_sink(None);
    rtc_caps_task.abort();
    display_thumb_flight.abort();
    window_thumb_flight.abort();
    abr_task.abort();
    fast_input_task.abort();
    gamepad_rumble_task.abort();
    file_accept_task.abort();
    client_mic_task.abort();
    client_mic.on_session_ended();
    auto_follow_task.abort();
    binary_asset_recv_task.abort();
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
    if let Some(pump) = gdi_pump.take() {
        pump.stop_async().await;
    }
    audio_stream_gen.fetch_add(1, Ordering::AcqRel);
    platform.stop_audio_stream();
    if let Some(task) = audio_pump_task {
        task.abort();
    }
    active_audio_kbps.store(0, Ordering::Release);
    session.set_audio_bitrate_kbps(0);
    platform.stop_cursor_tracker();
    if let Some(task) = cursor_pump_task {
        task.abort();
    }
    if let Some(ctrl) = video_handles.control()
        && let Some(ref t) = telemetry
        && t.is_enabled()
    {
        let (disp, ref_drop, qfull) = ctrl.take_drop_counters();
        t.add_drop_counters(disp, ref_drop, qfull);
        let measured = ctrl.measured_fps_x100();
        if measured > 0 {
            t.set_actual_hz_x100(measured);
        }
    }
    video_handles.stop().await;
    if let Some(ref t) = telemetry
        && t.is_enabled()
    {
        info!("[vela-diagnostics] {}", t.export_diagnostic_json());
    }

    if emergency_stop_mounted {
        platform.stop_emergency_stop_monitor();
    }
    platform.release_all_keys();
    platform.set_windows_native_keys(false);
    platform.set_logical_delta_mode(false);
    platform.clear_session_display_target();
    let plat_cleanup = Arc::clone(&platform);
    let superseded_cleanup = Arc::clone(&superseded_by_next);
    let _ = tokio::task::spawn_blocking(move || {
        // Detach all virtual gamepads immediately on session exit (including supersede reconnects)
        // so zero ghost Xbox/DS4 controllers or stuck inputs linger in Windows.
        plat_cleanup.disconnect_all_gamepads();
        // Evacuate stranded windows off the virtual display asynchronously while VDD bounds are
        // still active, then restore/detach VDD topology strictly BEFORE returning pulled windows
        // so a hung external window can never block display restore past SCM's 3s shutdown budget.
        // Re-check `superseded_cleanup` right before detaching so an incoming reconnect that
        // arrived during teardown keeps the VDD attached warm instead of racing detach/reattach.
        if superseded_cleanup.load(Ordering::Acquire) {
            info!(
                "Session superseded by incoming reconnect; restoring VDD settings without detaching for fast handover (gen={session_lease_gen})"
            );
            plat_cleanup.restore_virtual_display_for_generation(session_lease_gen, false);
        } else {
            info!(
                "Session disconnected; evacuating virtual display, restoring/detaching VDD (gen={session_lease_gen}), and returning pulled windows"
            );
            let evacuated = plat_cleanup.evacuate_virtual_display_windows();
            if evacuated > 0 {
                info!(
                    "Evacuated {evacuated} stranded window(s) from virtual display on session disconnect"
                );
            }
            if superseded_cleanup.load(Ordering::Acquire) {
                info!(
                    "Incoming reconnect arrived during disconnect evacuation; skipping VDD detach for warm handover (gen={session_lease_gen})"
                );
                plat_cleanup.restore_virtual_display_for_generation(session_lease_gen, false);
            } else {
                plat_cleanup.restore_virtual_display_for_generation(session_lease_gen, true);
                plat_cleanup.return_all_windows();
            }
        }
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
    use crate::gamepad::{GamepadBackend, GamepadManager, SimulatedGamepadBackend};
    use crate::updater::sha256_hex_bytes;
    use input_worker::MAC_KEYCODE_RETURN;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use vela_protocol::AudioFrameHeader;
    use vela_protocol::{
        AudioCodec, FastInputOp, GAMEPAD_BTN_SOUTH, GAMEPAD_BTN_TOUCHPAD, GamepadState,
        MouseButton, StillFormat, StillFrameHeader, VIDEO_FLAG_KEYFRAME, VideoFrameHeader,
    };
    use vela_transport::{ReceivedMedia, connect_race};

    type FocusProbeRecord = (i32, i32, (i32, i32, i32, i32));
    type UnlockTextRecord = (String, bool, bool);

    struct MockPlatform {
        inputs: Mutex<Vec<InputEvent>>,
        unlock_texts: Mutex<Vec<UnlockTextRecord>>,
        unlock_typing_delay_ms: AtomicU64,
        unlock_cancelled_count: AtomicUsize,
        return_windows_delay_ms: AtomicU64,
        fast_inputs: Mutex<Vec<FastInputPacket>>,
        spaces: Mutex<Vec<i8>>,
        zooms: Mutex<Vec<f32>>,
        clip_texts: Mutex<Vec<String>>,
        clip_images: Mutex<Vec<(String, Vec<u8>)>>,
        audio_on: AtomicBool,
        cursor_on: AtomicBool,
        windows_list: Mutex<Vec<WindowInfo>>,
        foreground_wid: Mutex<Option<u32>>,
        blocked_auto_follow_ids: Mutex<HashSet<u32>>,
        pulled: Mutex<Vec<u32>>,
        returned_all_count: AtomicUsize,
        vdd_restored_count: AtomicUsize,
        vdd_restored_without_detach_count: AtomicUsize,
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
        emit_keyframes_on_resume: AtomicBool,
        emit_pre_idr_pframe_after_restart: AtomicBool,
        suppress_initial_idr_after_restart: AtomicBool,
        retain_video_tx: AtomicBool,
        retained_video_tx: Mutex<Option<mpsc::Sender<EncodedVideoFrame>>>,
        retained_target_event_tx: Mutex<Option<mpsc::UnboundedSender<CaptureTargetEvent>>>,
        evacuate_started_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
        evacuate_release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        display_thumb_delay_ms: AtomicU64,
        window_thumb_delay_ms: AtomicU64,
        display_thumb_in_flight: AtomicUsize,
        display_thumb_max_concurrent: AtomicUsize,
        display_thumb_calls: AtomicUsize,
        window_thumb_in_flight: AtomicUsize,
        window_thumb_max_concurrent: AtomicUsize,
        window_thumb_calls: AtomicUsize,
        release_all_keys_count: AtomicUsize,
        profile_store: Option<Arc<WorkspaceProfileStore>>,
        telemetry: Option<Arc<SessionTelemetry>>,
        client_mic: Option<Arc<ClientMicReceiver>>,
        virtual_supported: AtomicBool,
        prefers_virtual: AtomicBool,
        monitors: Mutex<Vec<MonitorDescriptor>>,
        bound_target_device: Mutex<Option<String>>,
        bound_target_is_virtual: AtomicBool,
        call_trace: Mutex<Vec<String>>,
        gamepad_backend: Arc<SimulatedGamepadBackend>,
        gamepad_manager: GamepadManager,
        spatial: Mutex<WindowSpatialTracker>,
        guides: Mutex<Vec<(Vec<GuideAnnotation>, bool)>>,
        shared_geometry: Mutex<Option<Arc<SharedDisplayGeometry>>>,
        emergency_stop_tx: Mutex<Option<mpsc::Sender<()>>>,
        emergency_stop_starts: AtomicUsize,
        emergency_stop_stops: AtomicUsize,
        lock_screen_payload_override: Mutex<Option<(StillFormat, Bytes)>>,
        active_display_is_hdr: AtomicBool,
        vdd_hdr_supported: AtomicBool,
        vdd_hdr_reconcile_calls: AtomicUsize,
    }

    impl MockPlatform {
        fn new() -> Self {
            Self::with_gamepad_driver(true)
        }

        fn with_gamepad_driver(driver_installed: bool) -> Self {
            let (host_clip_tx, _) = broadcast::channel(16);
            let gamepad_backend = Arc::new(SimulatedGamepadBackend::new(driver_installed));
            let gamepad_manager = GamepadManager::with_backend(
                Arc::clone(&gamepad_backend) as Arc<dyn GamepadBackend>
            );
            Self {
                inputs: Mutex::new(Vec::new()),
                unlock_texts: Mutex::new(Vec::new()),
                unlock_typing_delay_ms: AtomicU64::new(0),
                unlock_cancelled_count: AtomicUsize::new(0),
                return_windows_delay_ms: AtomicU64::new(0),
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
                foreground_wid: Mutex::new(None),
                blocked_auto_follow_ids: Mutex::new(HashSet::new()),
                pulled: Mutex::new(Vec::new()),
                returned_all_count: AtomicUsize::new(0),
                vdd_restored_count: AtomicUsize::new(0),
                vdd_restored_without_detach_count: AtomicUsize::new(0),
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
                emit_keyframes_on_resume: AtomicBool::new(false),
                emit_pre_idr_pframe_after_restart: AtomicBool::new(false),
                suppress_initial_idr_after_restart: AtomicBool::new(false),
                retain_video_tx: AtomicBool::new(false),
                retained_video_tx: Mutex::new(None),
                retained_target_event_tx: Mutex::new(None),
                evacuate_started_tx: Mutex::new(None),
                evacuate_release_rx: Mutex::new(None),
                display_thumb_delay_ms: AtomicU64::new(0),
                window_thumb_delay_ms: AtomicU64::new(0),
                display_thumb_in_flight: AtomicUsize::new(0),
                display_thumb_max_concurrent: AtomicUsize::new(0),
                display_thumb_calls: AtomicUsize::new(0),
                window_thumb_in_flight: AtomicUsize::new(0),
                window_thumb_max_concurrent: AtomicUsize::new(0),
                window_thumb_calls: AtomicUsize::new(0),
                release_all_keys_count: AtomicUsize::new(0),
                profile_store: None,
                telemetry: None,
                client_mic: None,
                virtual_supported: AtomicBool::new(true),
                prefers_virtual: AtomicBool::new(true),
                monitors: Mutex::new(vec![MonitorDescriptor {
                    device_name: r"\\.\DISPLAY1".into(),
                    adapter_string: "Dell U2723QE".into(),
                    is_primary: true,
                    is_virtual: false,
                    left: 0,
                    top: 0,
                    width: 2560,
                    height: 1440,
                    scale: 1,
                    refresh_hz: 144,
                }]),
                bound_target_device: Mutex::new(None),
                bound_target_is_virtual: AtomicBool::new(false),
                call_trace: Mutex::new(Vec::new()),
                gamepad_backend,
                gamepad_manager,
                spatial: Mutex::new(WindowSpatialTracker::new()),
                guides: Mutex::new(Vec::new()),
                shared_geometry: Mutex::new(None),
                emergency_stop_tx: Mutex::new(None),
                emergency_stop_starts: AtomicUsize::new(0),
                emergency_stop_stops: AtomicUsize::new(0),
                lock_screen_payload_override: Mutex::new(None),
                active_display_is_hdr: AtomicBool::new(false),
                vdd_hdr_supported: AtomicBool::new(false),
                vdd_hdr_reconcile_calls: AtomicUsize::new(0),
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
        fn shared_display_geometry(&self) -> Option<Arc<SharedDisplayGeometry>> {
            self.shared_geometry.lock().unwrap().clone()
        }
        fn downloads_dir(&self) -> PathBuf {
            self.downloads.clone()
        }
        fn display_status(&self) -> DisplayModeStatus {
            let monitors = self.monitors.lock().unwrap();
            crate::display::select_active_display(
                &monitors,
                self.bound_target_is_virtual.load(Ordering::SeqCst),
            )
            .0
        }
        fn prefers_virtual_display(&self) -> bool {
            self.prefers_virtual.load(Ordering::SeqCst)
        }
        fn virtual_display_supported(&self) -> bool {
            self.virtual_supported.load(Ordering::SeqCst)
        }
        fn enumerate_displays(&self) -> Vec<MonitorDescriptor> {
            self.monitors.lock().unwrap().clone()
        }
        fn bind_session_display_target(&self, device_name: Option<String>, is_virtual: bool) {
            *self.bound_target_device.lock().unwrap() = device_name;
            self.bound_target_is_virtual
                .store(is_virtual, Ordering::SeqCst);
        }
        fn clear_session_display_target(&self) {
            *self.bound_target_device.lock().unwrap() = None;
            self.bound_target_is_virtual.store(false, Ordering::SeqCst);
        }
        fn target_monitor_bounds(&self) -> (i32, i32, i32, i32) {
            let monitors = self.monitors.lock().unwrap();
            if let Some(ref dev) = *self.bound_target_device.lock().unwrap()
                && let Some(bounds) = crate::display::find_monitor_bounds_for_device(&monitors, dev)
            {
                return bounds;
            }
            if let Some(pm) = crate::display::find_primary_monitor(&monitors) {
                return (pm.left, pm.top, i32::from(pm.width), i32::from(pm.height));
            }
            (0, 0, 1920, 1080)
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
            cancel: Arc<AtomicBool>,
        ) {
            let delay_ms = self.unlock_typing_delay_ms.load(Ordering::SeqCst);
            if delay_ms > 0 {
                let start = Instant::now();
                let target = Duration::from_millis(delay_ms);
                while start.elapsed() < target {
                    if cancel.load(Ordering::Acquire) {
                        self.unlock_cancelled_count.fetch_add(1, Ordering::SeqCst);
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            if cancel.load(Ordering::Acquire) {
                self.unlock_cancelled_count.fetch_add(1, Ordering::SeqCst);
                return;
            }
            self.unlock_texts.lock().unwrap().push((
                text.to_string(),
                wake_curtain_first,
                press_enter,
            ));
        }
        fn inject_fast_input(&self, pkt: &FastInputPacket) {
            self.fast_inputs.lock().unwrap().push(*pkt);
            if matches!(pkt.op_kind(), Ok(FastInputOp::GamepadState))
                && let Ok(state) = GamepadState::from_fast_packet(pkt)
            {
                self.gamepad_manager.update_state(&state);
            }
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
        fn foreground_window_id(&self) -> Option<u32> {
            *self.foreground_wid.lock().unwrap()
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
        fn return_window(&self, window_id: u32) {
            let restored = self.spatial.lock().unwrap().remove_return(window_id);
            for w in self.windows_list.lock().unwrap().iter_mut() {
                if w.window_id == window_id {
                    if let Some(ref rec) = restored {
                        let orig = rec.original_display_id.as_str();
                        w.is_on_virtual_display = orig.eq_ignore_ascii_case("virtual");
                        w.display_index = if w.is_on_virtual_display {
                            0
                        } else if orig.eq_ignore_ascii_case("primary") {
                            1
                        } else {
                            2
                        };
                    } else {
                        w.is_on_virtual_display = false;
                        w.display_index = 1;
                    }
                }
            }
        }
        fn return_all_windows(&self) {
            let drained = self.spatial.lock().unwrap().drain_all();
            if !drained.is_empty() {
                let mut windows = self.windows_list.lock().unwrap();
                for rec in drained {
                    if let Some(w) = windows.iter_mut().find(|w| w.window_id == rec.window_id) {
                        let orig = rec.original_display_id.as_str();
                        w.is_on_virtual_display = orig.eq_ignore_ascii_case("virtual");
                        w.display_index = if w.is_on_virtual_display {
                            0
                        } else if orig.eq_ignore_ascii_case("primary") {
                            1
                        } else {
                            2
                        };
                    }
                }
            }
            let stopped_before = self
                .video_control
                .lock()
                .unwrap()
                .as_ref()
                .map(|c| c.is_stopped());
            self.call_trace.lock().unwrap().push(format!(
                "return_all_windows(video_stopped={stopped_before:?})"
            ));
            let delay_ms = self.return_windows_delay_ms.load(Ordering::SeqCst);
            if delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            self.returned_all_count.fetch_add(1, Ordering::SeqCst);
        }
        fn list_display_bounds(&self) -> Vec<DisplayPlacementBounds> {
            let monitors = self.monitors.lock().unwrap();
            display_placement_bounds_from_monitors(&monitors, None)
        }
        fn list_window_locations(&self, app_filter: Option<&str>) -> Vec<WindowLocationEntry> {
            let displays = self.list_display_bounds();
            let fg_id = self.foreground_window_id();
            let tracker = self.spatial.lock().unwrap();
            let raw: Vec<RawSpatialWindow> = self
                .windows_list
                .lock()
                .unwrap()
                .iter()
                .map(|w| {
                    let display_id = if let Some(rec) = tracker.get(w.window_id) {
                        rec.current_display_id.clone()
                    } else if w.is_on_virtual_display {
                        "virtual".into()
                    } else if w.display_index >= 2 {
                        displays
                            .get(w.display_index as usize)
                            .map(|d| d.display_id.clone())
                            .unwrap_or_else(|| "primary".into())
                    } else {
                        "primary".into()
                    };
                    RawSpatialWindow {
                        window_id: w.window_id,
                        pid: u32::try_from(w.pid.max(0)).unwrap_or(0),
                        app_name: w.app_name.clone(),
                        bundle_id: w.bundle_id.clone(),
                        title: w.title.clone(),
                        display_id,
                        is_frontmost: fg_id == Some(w.window_id),
                        rect: (100, 100, 900, 700),
                    }
                })
                .collect();
            build_window_location_entries(&raw, &displays, &tracker, app_filter, std::process::id())
        }
        fn move_window_to_display(
            &self,
            window_id: u32,
            target_display: &str,
            _fit_to_display: bool,
        ) -> std::result::Result<MoveWindowOutcome, (String, String, bool)> {
            if window_id == 0 {
                return Err((
                    "INVALID_PARAM".into(),
                    "window_id must be non-zero".into(),
                    false,
                ));
            }
            let displays = self.list_display_bounds();
            let target = resolve_strict_display_target(&displays, target_display)?;
            let mut windows = self.windows_list.lock().unwrap();
            let win = windows
                .iter_mut()
                .find(|w| w.window_id == window_id)
                .ok_or_else(|| {
                    (
                        "TARGET_NOT_FOUND".to_string(),
                        format!("window #{window_id} does not exist"),
                        true,
                    )
                })?;
            if win.pid <= 0 || win.pid as u32 == std::process::id() {
                return Err((
                    "PERMISSION_DENIED".into(),
                    "cannot move Vela host own window".into(),
                    false,
                ));
            }
            let mut tracker = self.spatial.lock().unwrap();
            let current_origin = if let Some(rec) = tracker.get(window_id) {
                rec.current_display_id.clone()
            } else if win.is_on_virtual_display {
                "virtual".into()
            } else {
                "primary".into()
            };
            let rec = tracker.record_move(
                window_id,
                win.pid as u32,
                win.app_name.clone(),
                win.bundle_id.clone(),
                current_origin,
                target.display_id.clone(),
                SavedWindowRect {
                    left: 100,
                    top: 100,
                    width: 900,
                    height: 700,
                    was_maximized: false,
                },
            );
            win.is_on_virtual_display = target.is_virtual;
            win.display_index = if target.is_virtual {
                0
            } else if target.is_primary {
                1
            } else {
                2
            };
            Ok(MoveWindowOutcome {
                window_id,
                app_name: rec.app_name,
                display_id: rec.current_display_id,
                original_display_id: rec.original_display_id,
                moved_by_vela: true,
            })
        }
        fn moved_window_count(&self) -> usize {
            self.spatial.lock().unwrap().len()
        }
        fn capture_display_jpeg(
            &self,
            display_id: Option<&str>,
            _max_width: u16,
            _quality: f32,
        ) -> std::result::Result<(u16, u16, Vec<u8>, String), (String, String, bool)> {
            let displays = self.list_display_bounds();
            let raw = display_id.unwrap_or("primary");
            let d = resolve_strict_display_target(&displays, raw)?;
            Ok((
                d.monitor_rect.2.max(1) as u16,
                d.monitor_rect.3.max(1) as u16,
                vec![0xFF, 0xD8, 0xFF, 0xD9],
                d.display_id.clone(),
            ))
        }
        fn show_guide_overlay(&self, annotations: &[GuideAnnotation], clear: bool) {
            self.guides
                .lock()
                .unwrap()
                .push((annotations.to_vec(), clear));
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
        fn start_video_session_with_events(
            &self,
            req: VideoSessionRequest,
            video_tx: mpsc::Sender<EncodedVideoFrame>,
            target_event_tx: Option<mpsc::UnboundedSender<CaptureTargetEvent>>,
        ) -> Option<StartedVideoSession> {
            *self.retained_target_event_tx.lock().unwrap() = target_event_tx;
            self.start_video_session(req, video_tx)
        }
        fn evacuate_virtual_display_windows(&self) -> usize {
            if let Some(tx) = self.evacuate_started_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = self.evacuate_release_rx.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(2));
            }
            0
        }
        fn start_video_session(
            &self,
            req: VideoSessionRequest,
            video_tx: mpsc::Sender<EncodedVideoFrame>,
        ) -> Option<StartedVideoSession> {
            self.call_trace.lock().unwrap().push(format!(
                "start_video:{}:{}x{}",
                req.target_device_name.as_deref().unwrap_or("none"),
                req.width,
                req.height
            ));
            let call_num = {
                let mut reqs = self.video_requests.lock().unwrap();
                reqs.push(req.clone());
                reqs.len()
            };
            let ctrl = CaptureControl::new(req.fps, req.bitrate_kbps, req.hide_cursor);
            *self.video_control.lock().unwrap() = Some(Arc::clone(&ctrl));
            if self.retain_video_tx.load(Ordering::SeqCst) {
                *self.retained_video_tx.lock().unwrap() = Some(video_tx.clone());
            }
            if call_num > 1
                && self
                    .emit_pre_idr_pframe_after_restart
                    .load(Ordering::SeqCst)
            {
                // Inject a stray non-keyframe P-frame before the post-switch IDR to verify
                // `video_pump` drops undecodable pre-IDR P-frames and delivers the fresh IDR first.
                let _ = video_tx.try_send(EncodedVideoFrame {
                    header: VideoFrameHeader {
                        gop_id: 1,
                        frame_id: 1,
                        pts_us: 500,
                        width: req.width,
                        height: req.height,
                        codec: req.codec,
                        flags: 0,
                    },
                    payload: Bytes::from_static(b"\x00\x00\x00\x01\x41stray-p"),
                    encode_us: 1_000,
                    acquired_at: None,
                });
            }
            if !(call_num > 1
                && self
                    .suppress_initial_idr_after_restart
                    .load(Ordering::SeqCst))
            {
                let _ = video_tx.try_send(EncodedVideoFrame {
                    header: VideoFrameHeader {
                        gop_id: 1,
                        frame_id: if call_num > 1
                            && self
                                .emit_pre_idr_pframe_after_restart
                                .load(Ordering::SeqCst)
                        {
                            2
                        } else {
                            1
                        },
                        pts_us: 1_000,
                        width: req.width,
                        height: req.height,
                        codec: req.codec,
                        flags: VIDEO_FLAG_KEYFRAME,
                    },
                    payload: Bytes::from_static(b"\x00\x00\x00\x01\x65mock-idr"),
                    encode_us: 3_250,
                    acquired_at: None,
                });
            }
            let join_handle = if self.emit_keyframes_on_resume.load(Ordering::SeqCst) {
                let ctrl_loop = Arc::clone(&ctrl);
                // Capture baseline generation BEFORE spawning so an OS thread scheduling delay
                // on busy CI runners can never miss a `request_keyframe()` issued right after start.
                let mut last_kf_gen = ctrl_loop.keyframe_generation();
                Some(std::thread::spawn(move || {
                    let mut next_gop: u32 = 1;
                    let mut next_frame: u32 = 1;
                    while !ctrl_loop.is_stopped() && !video_tx.is_closed() {
                        if ctrl_loop.is_paused() {
                            std::thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        let cur_kf_gen = ctrl_loop.keyframe_generation();
                        if cur_kf_gen != last_kf_gen {
                            last_kf_gen = cur_kf_gen;
                            next_gop = next_gop.saturating_add(1);
                            next_frame = next_frame.saturating_add(1);
                            let _ = video_tx.blocking_send(EncodedVideoFrame {
                                header: VideoFrameHeader {
                                    gop_id: next_gop,
                                    frame_id: next_frame,
                                    pts_us: u64::from(next_frame) * 1_000,
                                    width: req.width,
                                    height: req.height,
                                    codec: req.codec,
                                    flags: VIDEO_FLAG_KEYFRAME,
                                },
                                payload: Bytes::from_static(b"\x00\x00\x00\x01\x65mock-warm-idr"),
                                encode_us: 2_100,
                                acquired_at: None,
                            });
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }))
            } else {
                None
            };
            Some(StartedVideoSession::new(ctrl, join_handle))
        }
        fn start_audio_stream(
            &self,
            tx: crate::audio::AudioRingSender,
            _frame_10ms: Arc<AtomicBool>,
        ) {
            self.audio_on.store(true, Ordering::SeqCst);
            let _ = tx.push(
                AudioFrameHeader {
                    seq: 1,
                    pts_us: 20_000,
                    sample_rate: 48_000,
                    channels: 2,
                    codec: AudioCodec::Pcm16,
                },
                Bytes::from(vec![0u8; 64]),
                false,
            );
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
                    in_bounds: true,
                    input_echo_seq: 0,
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
            self.call_trace.lock().unwrap().push(format!(
                "ensure_vdd:{}x{}(video_stopped={stopped_before:?})",
                norm.width, norm.height
            ));
            self.vdd_video_stopped_before_call
                .lock()
                .unwrap()
                .push(stopped_before);
            self.vdd_specs.lock().unwrap().push(norm);
            let virt_mon = MonitorDescriptor {
                device_name: r"\\.\DISPLAY2".into(),
                adapter_string: "SudoMaker Virtual Display".into(),
                is_primary: false,
                is_virtual: true,
                left: 2560,
                top: 1440,
                width: norm.width,
                height: norm.height,
                scale: norm.scale,
                refresh_hz: norm.refresh_hz,
            };
            {
                let mut monitors = self.monitors.lock().unwrap();
                monitors.retain(|m| !m.is_virtual);
                monitors.push(virt_mon.clone());
            }
            Some(VirtualDisplayResult::VirtualActive(ActiveVirtualDisplay {
                driver: VddDriverKind::SudoVda,
                monitor: virt_mon,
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
            self.bound_target_device
                .lock()
                .unwrap()
                .clone()
                .or_else(|| {
                    self.monitors
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|m| m.is_virtual)
                        .map(|m| m.device_name.clone())
                })
        }
        fn is_active_display_hdr(&self, _target_device_name: Option<&str>) -> bool {
            self.active_display_is_hdr.load(Ordering::SeqCst)
        }
        fn reconcile_virtual_display_hdr(
            &self,
            client_supports_hdr_pq: bool,
            requested_color_mode: VideoColorMode,
        ) -> bool {
            self.vdd_hdr_reconcile_calls.fetch_add(1, Ordering::SeqCst);
            if !self.vdd_hdr_supported.load(Ordering::SeqCst)
                || !self.bound_target_is_virtual.load(Ordering::SeqCst)
            {
                return false;
            }
            let wants_hdr = client_supports_hdr_pq
                && !matches!(requested_color_mode, VideoColorMode::Sdr8Bit420);
            let prev = self.active_display_is_hdr.swap(wants_hdr, Ordering::SeqCst);
            prev != wants_hdr
        }
        fn restore_virtual_display(&self) {
            let stopped_before = self
                .video_control
                .lock()
                .unwrap()
                .as_ref()
                .map(|c| c.is_stopped());
            self.call_trace
                .lock()
                .unwrap()
                .push(format!("restore_vdd(video_stopped={stopped_before:?})"));
            self.monitors.lock().unwrap().retain(|m| !m.is_virtual);
            self.vdd_restored_count.fetch_add(1, Ordering::SeqCst);
        }
        fn restore_virtual_display_without_detach(&self) {
            let stopped_before = self
                .video_control
                .lock()
                .unwrap()
                .as_ref()
                .map(|c| c.is_stopped());
            self.call_trace
                .lock()
                .unwrap()
                .push(format!("restore_vdd(video_stopped={stopped_before:?})"));
            self.vdd_restored_without_detach_count
                .fetch_add(1, Ordering::SeqCst);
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
        fn release_all_keys(&self) {
            self.release_all_keys_count.fetch_add(1, Ordering::SeqCst);
            self.gamepad_manager.reset_all_neutral();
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
            let cur = self.window_thumb_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.window_thumb_max_concurrent
                .fetch_max(cur, Ordering::SeqCst);
            self.window_thumb_calls.fetch_add(1, Ordering::SeqCst);
            let delay_ms = self.window_thumb_delay_ms.load(Ordering::SeqCst);
            if delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            self.window_thumb_in_flight.fetch_sub(1, Ordering::SeqCst);
            vec![WindowThumbnailEntry {
                window_id: 101,
                width: max_width.min(640),
                height: max_height.min(480),
                jpeg_base64: "iVBORw0KGgo=".into(),
            }]
        }
        fn capture_display_thumbnails(
            &self,
            max_width: u16,
            max_height: u16,
        ) -> Vec<DisplayThumbnailEntry> {
            let cur = self.display_thumb_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.display_thumb_max_concurrent
                .fetch_max(cur, Ordering::SeqCst);
            self.display_thumb_calls.fetch_add(1, Ordering::SeqCst);
            let delay_ms = self.display_thumb_delay_ms.load(Ordering::SeqCst);
            if delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            self.display_thumb_in_flight.fetch_sub(1, Ordering::SeqCst);
            let monitors = self.monitors.lock().unwrap().clone();
            crate::windows_mgr::capture_display_thumbnails_with(
                &monitors,
                max_width,
                max_height,
                |_mon, dw, dh| Some(vec![0x90u8; usize::from(dw) * usize::from(dh) * 4]),
            )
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
            let (format, payload) = self
                .lock_screen_payload_override
                .lock()
                .unwrap()
                .clone()
                .unwrap_or((StillFormat::Png, Bytes::from_static(b"\x89PNGwinlogon")));
            Some(EncodedStillFrame {
                header: StillFrameHeader {
                    gop_id,
                    frame_id,
                    width: 1920,
                    height: 1080,
                    format,
                },
                payload,
            })
        }
        fn workspace_profile_store(&self) -> Option<Arc<WorkspaceProfileStore>> {
            self.profile_store.clone()
        }
        fn telemetry(&self) -> Option<Arc<SessionTelemetry>> {
            self.telemetry.clone()
        }
        fn client_mic_receiver(&self) -> Option<Arc<ClientMicReceiver>> {
            self.client_mic.clone()
        }
        fn gamepad_driver_ready(&self) -> bool {
            self.gamepad_manager.is_driver_installed()
        }
        fn connect_gamepad(
            &self,
            slot: u8,
            kind: GamepadKind,
            name: &str,
            rumble_tx: mpsc::Sender<GamepadRumbleEvent>,
        ) -> GamepadStatusSnapshot {
            self.gamepad_manager
                .connect_slot(slot, kind, name.to_string(), rumble_tx)
        }
        fn disconnect_gamepad(&self, slot: u8) -> GamepadStatusSnapshot {
            self.gamepad_manager.disconnect_slot(slot)
        }
        fn disconnect_all_gamepads(&self) {
            self.gamepad_manager.disconnect_all();
        }
        fn active_gamepads(&self) -> Vec<ActiveGamepadSummary> {
            self.gamepad_manager.active_gamepads()
        }
        fn capture_snapshot(
            &self,
            request_id: u32,
            _display_id: Option<&str>,
            _window_id: Option<u32>,
            max_width: u16,
            format: StillFormat,
        ) -> Result<EncodedStillFrame, (String, String, bool)> {
            let (w, h) = crate::capture::compute_snapshot_dimensions(1920, 1080, max_width);
            Ok(EncodedStillFrame {
                header: StillFrameHeader {
                    gop_id: vela_protocol::SNAPSHOT_GOP_ID,
                    frame_id: request_id,
                    width: w,
                    height: h,
                    format,
                },
                payload: Bytes::from_static(b"\x89PNG\r\n\x1a\nmock-snapshot"),
            })
        }
        fn capture_ax_tree(
            &self,
            _display_id: Option<&str>,
            window_id: Option<u32>,
            _max_depth: u8,
            _max_nodes: u16,
        ) -> Result<crate::ax_tree::WinAxTreeCapture, (String, String, bool)> {
            Ok(crate::ax_tree::WinAxTreeCapture {
                generation: 1,
                window_id: window_id.or(Some(101)),
                truncated: false,
                elapsed_ms: 4,
                elements: vec![
                    vela_protocol::AxElementNode {
                        token: "s00000001:0".into(),
                        role: "Button".into(),
                        subrole: "Button".into(),
                        name: "Submit".into(),
                        value: String::new(),
                        rect_norm: [0.4, 0.5, 0.2, 0.08],
                        actions: vec!["AXPress".into()],
                        enabled: true,
                        focused: false,
                        is_secure: false,
                    },
                    vela_protocol::AxElementNode {
                        token: "s00000001:1".into(),
                        role: "Edit".into(),
                        subrole: "PasswordBox".into(),
                        name: "Password".into(),
                        value: String::new(),
                        rect_norm: [0.4, 0.3, 0.2, 0.06],
                        actions: vec![],
                        enabled: true,
                        focused: false,
                        is_secure: true,
                    },
                ],
            })
        }
        fn perform_ax_action(
            &self,
            token: &str,
            action: &str,
            _text: Option<&str>,
        ) -> crate::ax_tree::WinAxActionOutcome {
            if token == "s00000001:0" && action == "press" {
                crate::ax_tree::WinAxActionOutcome {
                    ok: true,
                    error_code: None,
                    message: String::new(),
                    retryable: false,
                }
            } else if token == "s00000001:1" {
                crate::ax_tree::WinAxActionOutcome {
                    ok: false,
                    error_code: Some("SECURE_FIELD_BLOCKED".into()),
                    message: "Password field blocked".into(),
                    retryable: false,
                }
            } else {
                crate::ax_tree::WinAxActionOutcome {
                    ok: false,
                    error_code: Some("STALE_ELEMENT".into()),
                    message: format!("Stale token {token}"),
                    retryable: true,
                }
            }
        }
        fn inspect_ax_at(
            &self,
            _x_norm: f32,
            _y_norm: f32,
        ) -> (String, String, String, Vec<String>) {
            (
                "Button".into(),
                "Submit".into(),
                String::new(),
                vec!["AXPress".into()],
            )
        }
        fn reset_ax_tree_session(&self) {
            self.call_trace
                .lock()
                .unwrap()
                .push("reset_ax_tree_session".into());
        }
        fn start_emergency_stop_monitor(&self, tx: mpsc::Sender<()>) {
            self.emergency_stop_starts.fetch_add(1, Ordering::SeqCst);
            *self.emergency_stop_tx.lock().unwrap() = Some(tx);
        }
        fn stop_emergency_stop_monitor(&self) {
            self.emergency_stop_stops.fetch_add(1, Ordering::SeqCst);
            *self.emergency_stop_tx.lock().unwrap() = None;
        }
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

        // 0. Un-offered transfer_id must be rejected at the transport authorizer BEFORE any disk write.
        assert!(client.send_file_stream(99_999, &f1).await.is_err());
        let stray_parts: Vec<_> = std::fs::read_dir(&dl_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(
            stray_parts.is_empty(),
            "unauthorized stream must never create a temp file"
        );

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
        // A second offer must not replace a previously accepted file.
        client
            .send_control(&ControlMessage::FileOffer {
                transfer_id: 1,
                filename: "other.txt".into(),
                size_bytes: 11,
                sha256_hex: String::new(),
            })
            .await
            .unwrap();
        assert!(
            matches!(
                client.recv_control().await.unwrap(),
                ControlMessage::FileResponse {
                    transfer_id: 1,
                    accepted: false,
                    ..
                }
            ),
            "duplicate offer must not replace the accepted metadata"
        );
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
                done: true,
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

        // The directory can disappear between consent and the start of a stream.
        let offer = |transfer_id| ControlMessage::FileOffer {
            transfer_id,
            filename: "recovered.txt".into(),
            size_bytes: 11,
            sha256_hex: sha256_hex_bytes(b"version-one"),
        };
        client.send_control(&offer(5)).await.unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::FileResponse { accepted: true, .. }
        ));
        let offline = dl_dir.with_extension("offline");
        std::fs::rename(&dl_dir, &offline).unwrap();
        std::fs::write(&dl_dir, b"blocked").unwrap();
        let result = client
            .send_file_stream(5, &offline.join("src/notes.txt"))
            .await;
        std::fs::remove_file(&dl_dir).unwrap();
        std::fs::rename(&offline, &dl_dir).unwrap();
        assert!(result.is_err());
        client.send_control(&offer(6)).await.unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::FileResponse { accepted: true, .. }
        ));
        tokio::time::timeout(Duration::from_secs(3), client.send_file_stream(6, &f1))
            .await
            .expect("receiver must survive an IO error")
            .unwrap();
        assert!(
            matches!(client.recv_control().await.unwrap(), ControlMessage::FileProgress { transfer_id: 6, done: true, ref error, .. } if error.is_empty())
        );

        std::fs::remove_dir_all(&dl_dir).unwrap();
        std::fs::write(&dl_dir, b"not a downloads directory").unwrap();
        client
            .send_control(&ControlMessage::FileOffer {
                transfer_id: 4,
                filename: "blocked.txt".into(),
                size_bytes: 11,
                sha256_hex: String::new(),
            })
            .await
            .unwrap();
        assert!(
            matches!(
                client.recv_control().await.unwrap(),
                ControlMessage::FileResponse {
                    transfer_id: 4,
                    accepted: false,
                    ..
                }
            ),
            "an unusable destination cannot accept an upload"
        );
        std::fs::remove_file(&dl_dir).unwrap();

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
        let _ = std::fs::remove_dir_all(&dl_dir);
    }

    #[tokio::test]
    async fn full_quic_windows_session_streams_video_audio_cursor_fast_input_and_clipboard() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let telemetry = Arc::new(SessionTelemetry::new(true));
        let mut platform_raw = MockPlatform::new();
        platform_raw.telemetry = Some(Arc::clone(&telemetry));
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

        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Pixel".into(),
                width: 2560,
                height: 1600,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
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

        let displays_update = client.recv_control().await.unwrap();
        assert!(matches!(
            displays_update,
            ControlMessage::HostDisplaysUpdate {
                ref displays,
                ref active_display_id,
                virtual_supported: true,
            } if active_display_id == "virtual" && displays.len() == 2
        ));

        let initial_lock = client.recv_control().await.unwrap();
        assert_eq!(
            initial_lock,
            ControlMessage::ScreenLockState {
                locked: false,
                screen_sharing_available: false,
                suggested_username: String::new(),
            }
        );

        let media = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("media timeout")
            .expect("media frame");
        match media {
            ReceivedMedia::Video { header, .. } => {
                assert!(header.is_keyframe());
                assert_eq!(header.width, 2560);
            }
            other => {
                panic!("expected initial video IDR (and zero unlocked still PNGs), got {other:?}")
            }
        }

        client
            .send_control(&ControlMessage::ClientCapabilities {
                max_refresh_hz: 120,
                form_factor: "tablet".into(),
                display_placement: "right".into(),
                supports_hevc_10bit: true,
                supports_hevc_444: false,
                supports_client_cursor: true,
                supports_stylus: true,
                supports_client_mic: true,
                color_primaries: None,
                color_transfer: None,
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

        // Opt-in telemetry recorded both video encode latency and Ping/RTT samples!
        let snap = telemetry.snapshot();
        assert!(snap.enabled);
        assert_eq!(snap.frames_recorded, 1);
        assert_eq!(snap.capture_encode.p50_us, 3_250);
        assert_eq!(snap.rtt.count, 1);
        assert_eq!(snap.ping_processing.count, 1);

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
    async fn workspace_profile_restores_saved_preferences_on_reconnect() {
        let dir = std::env::temp_dir().join(format!(
            "vela-session-profile-reconnect-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(WorkspaceProfileStore::load(
            dir.join("workspace-profiles.json"),
        ));
        store.upsert(
            "MatePad Pro",
            WorkspaceProfile {
                display_placement: "left".into(),
                target_refresh_hz: 120,
                color_mode: "10bit_420".into(),
                preferred_scale: 2,
                preferred_display_target: None,
                updated_at_epoch_sec: 100,
            },
        );

        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let mut platform_raw = MockPlatform::new();
        platform_raw.profile_store = Some(Arc::clone(&store));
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

        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "MatePad Pro".into(),
                width: 2560,
                height: 1600,
                scale: 1,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        let _ = client.recv_control().await.unwrap(); // HelloAck
        let _ = client.recv_control().await.unwrap(); // HostCapabilities
        let _ = client.recv_control().await.unwrap(); // HostDisplaysUpdate
        let _ = client.recv_control().await.unwrap(); // ScreenLockState
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();

        // Restored saved profile must apply left placement, 120Hz, 10-bit color mode, and scale 2.
        {
            let specs = platform.vdd_specs.lock().unwrap();
            assert_eq!(specs[0].placement, DisplayPlacement::Left);
            assert_eq!(specs[0].refresh_hz, 120);
            assert_eq!(specs[0].scale, 2);
            let reqs = platform.video_requests.lock().unwrap();
            assert_eq!(reqs[0].color_mode, VideoColorMode::Hdr10Bit420);
            assert_eq!(reqs[0].fps, 120);
        }

        // Updating placement persists back into the store.
        client
            .send_control(&ControlMessage::DisplayPlacementControl {
                placement: "right".into(),
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        assert_eq!(
            store.get("MatePad Pro").unwrap().placement(),
            DisplayPlacement::Right
        );
        server.close();
        let _ = std::fs::remove_dir_all(&dir);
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

        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Phone".into(),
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
            ControlMessage::HostDisplaysUpdate {
                ref active_display_id,
                virtual_supported: true,
                ..
            } if active_display_id == "virtual"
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

        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();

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
        // On an SDR desktop (`desktop_is_hdr == false`), 10-bit HEVC resolves to Main10 SDR BT.709
        // (`Sdr10Bit420Bt709`) rather than falsely tagging an SDR monitor as BT.2020 PQ HDR.
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged {
                color_primaries: Some(ref p),
                color_transfer: Some(ref t),
                ..
            } if p == "bt709" && t == "sdr"
        ));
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
            assert!(inputs.iter().all(|ev| matches!(
                ev,
                InputEvent::PointerMove { x_norm, y_norm }
                    if (*x_norm - 0.5).abs() < 1e-4 && (*y_norm - 0.5).abs() < 1e-4
            )));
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

        client
            .send_control(&ControlMessage::PullWindow { window_id: 101 })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::WindowListResponse { windows } if windows.len() == 1
        ));
        assert_eq!(*platform.pulled.lock().unwrap(), vec![101]);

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

        {
            let lock_tx = platform.lock_tx.lock().unwrap().clone().unwrap();
            lock_tx
                .send(LockStateSnapshot {
                    state: crate::lock_screen::DesktopState::Locked,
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
        // Mid-session Interactive -> Locked pauses WGC/MF (keeping VDD attached!) and pushes
        // honest Primary-only DisplayChanged + HostDisplaysUpdate(virtual_supported=false).
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged { .. }
        ));
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::HostDisplaysUpdate {
                ref active_display_id,
                virtual_supported: false,
                ..
            } if active_display_id == "primary"
        ));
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
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged { .. }
        ));
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::HostDisplaysUpdate { .. }
        ));
        tokio::time::sleep(Duration::from_millis(40)).await;
        let kf_after_unlock = platform
            .video_control
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .keyframe_generation();
        assert!(kf_after_unlock > kf_before_unlock);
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
        assert_eq!(
            *platform.vdd_video_stopped_before_call.lock().unwrap(),
            vec![None, Some(true)]
        );
        server.close();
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
            state: crate::lock_screen::DesktopState::Locked,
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
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        let _ = client.recv_control().await.unwrap(); // HelloAck
        let _ = client.recv_control().await.unwrap(); // HostCapabilities
        let _ = client.recv_control().await.unwrap(); // HostDisplaysUpdate
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::ScreenLockState { locked: true, .. }
        ));
        assert!(platform.inputs.lock().unwrap().is_empty());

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

        let deadline_unlock1 = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline_unlock1 {
            if !platform.unlock_texts.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        {
            let unlocks = platform.unlock_texts.lock().unwrap();
            assert_eq!(unlocks.len(), 1);
            assert_eq!(unlocks[0], ("123456".to_string(), true, true));
        }
        assert!(platform.inputs.lock().unwrap().is_empty());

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
        let deadline_unlock2 = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline_unlock2 {
            if platform.unlock_texts.lock().unwrap().len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        {
            let unlocks = platform.unlock_texts.lock().unwrap();
            assert_eq!(unlocks.len(), 2);
            assert_eq!(unlocks[1], ("Pass!9".to_string(), false, true));
        }

        {
            let lock_tx = platform.lock_tx.lock().unwrap().clone().unwrap();
            lock_tx.send(LockStateSnapshot::default()).await.unwrap();
        }
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::ScreenLockState { locked: false, .. }
        ));
        let deadline_warp = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline_warp {
            let warped = matches!(
                platform.inputs.lock().unwrap().last(),
                Some(InputEvent::PointerMove { x_norm, y_norm })
                    if (*x_norm - 0.5).abs() < 1e-4 && (*y_norm - 0.5).abs() < 1e-4
            );
            if warped {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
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
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        let _ = client.recv_control().await.unwrap(); // HelloAck
        let _ = client.recv_control().await.unwrap(); // HostCapabilities
        let _ = client.recv_control().await.unwrap(); // HostDisplaysUpdate
        let _ = client.recv_control().await.unwrap(); // ScreenLockState
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();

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
        assert_eq!(*platform.pulled.lock().unwrap(), vec![303]);

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
    }

    #[tokio::test]
    async fn taskbar_click_pulls_existing_primary_window_and_disconnect_restores_all() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let platform = Arc::new(MockPlatform::new());
        // Pre-existing window already open on the physical primary monitor BEFORE session starts.
        platform.windows_list.lock().unwrap().push(WindowInfo {
            window_id: 401,
            pid: 7001,
            app_name: "Chrome".into(),
            bundle_id: "chrome.exe".into(),
            title: "Main Monitor Browser".into(),
            display_index: 1,
            is_on_virtual_display: false,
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

        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "MacBook Pro".into(),
                width: 3840,
                height: 2160,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        let _ = client.recv_control().await.unwrap(); // HelloAck
        let _ = client.recv_control().await.unwrap(); // HostCapabilities
        let _ = client.recv_control().await.unwrap(); // HostDisplaysUpdate
        let _ = client.recv_control().await.unwrap(); // ScreenLockState

        // Existing window 401 was seeded into `known_window_ids` on Hello, so it is NOT pulled yet.
        assert!(platform.pulled.lock().unwrap().is_empty());

        // Simulate user clicking Chrome's taskbar icon on the virtual display:
        // Windows activates existing primary-monitor window 401 as the foreground window.
        *platform.foreground_wid.lock().unwrap() = Some(401);
        client
            .send_control(&ControlMessage::Input(InputEvent::PointerButton {
                x_norm: 0.35,
                y_norm: 0.98,
                button: MouseButton::Left,
                down: true,
                use_current_pos: false,
            }))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Input(InputEvent::PointerButton {
                x_norm: 0.35,
                y_norm: 0.98,
                button: MouseButton::Left,
                down: false,
                use_current_pos: false,
            }))
            .await
            .unwrap();

        let pushed_list = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let msg = client.recv_control().await.unwrap();
                if matches!(msg, ControlMessage::WindowListResponse { .. }) {
                    break msg;
                }
            }
        })
        .await
        .expect("activated window pull WindowListResponse timeout");
        assert!(matches!(
            pushed_list,
            ControlMessage::WindowListResponse { ref windows }
                if windows.iter().any(|w| w.window_id == 401 && w.is_on_virtual_display)
        ));
        assert_eq!(*platform.pulled.lock().unwrap(), vec![401]);

        // Explicitly returning window 401 suppresses pulling it back while it stays foreground.
        client
            .send_control(&ControlMessage::ReturnWindow { window_id: 401 })
            .await
            .unwrap();
        let returned_list = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let msg = client.recv_control().await.unwrap();
                if matches!(msg, ControlMessage::WindowListResponse { .. }) {
                    break msg;
                }
            }
        })
        .await
        .expect("return window WindowListResponse timeout");
        assert!(matches!(
            returned_list,
            ControlMessage::WindowListResponse { ref windows }
                if windows.iter().any(|w| w.window_id == 401 && !w.is_on_virtual_display)
        ));

        // A click while 401 is still foreground must respect suppression and NOT re-pull 401.
        client
            .send_control(&ControlMessage::Input(InputEvent::PointerButton {
                x_norm: 0.5,
                y_norm: 0.5,
                button: MouseButton::Left,
                down: true,
                use_current_pos: false,
            }))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Input(InputEvent::PointerButton {
                x_norm: 0.5,
                y_norm: 0.5,
                button: MouseButton::Left,
                down: false,
                use_current_pos: false,
            }))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(320)).await;
        assert_eq!(*platform.pulled.lock().unwrap(), vec![401]);

        // Once foreground moves away and user clicks another primary window (402) via drag (>8px),
        // drag release must NOT trigger auto-follow pull-back.
        platform.windows_list.lock().unwrap().push(WindowInfo {
            window_id: 402,
            pid: 7002,
            app_name: "Code".into(),
            bundle_id: "code.exe".into(),
            title: "Drag Target".into(),
            display_index: 1,
            is_on_virtual_display: false,
        });
        // First click with no foreground window clears suppression for 401 and seeds 402 into known.
        *platform.foreground_wid.lock().unwrap() = None;
        client
            .send_control(&ControlMessage::WindowListRequest)
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let msg = client.recv_control().await.unwrap();
                if matches!(msg, ControlMessage::WindowListResponse { .. }) {
                    break msg;
                }
            }
        })
        .await
        .expect("window list seed timeout");
        *platform.foreground_wid.lock().unwrap() = Some(402);
        client
            .send_control(&ControlMessage::Input(InputEvent::PointerButton {
                x_norm: 0.2,
                y_norm: 0.2,
                button: MouseButton::Left,
                down: true,
                use_current_pos: false,
            }))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Input(InputEvent::PointerButton {
                x_norm: 0.7,
                y_norm: 0.2,
                button: MouseButton::Left,
                down: false,
                use_current_pos: false,
            }))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(320)).await;
        assert_eq!(*platform.pulled.lock().unwrap(), vec![401]);

        // Disconnect must automatically restore all pulled windows back to the physical monitor.
        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        assert_eq!(platform.returned_all_count.load(Ordering::SeqCst), 1);
        server.close();
    }

    #[tokio::test]
    async fn client_mic_0x08_streams_frames_and_respects_audio_mic_control() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let mic = Arc::new(ClientMicReceiver::new());
        let mut platform_raw = MockPlatform::new();
        platform_raw.client_mic = Some(Arc::clone(&mic));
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

        // Open the QUIC control stream first (disabled) so `server.accept()` completes.
        client
            .send_control(&ControlMessage::AudioMicControl { mic_enabled: false })
            .await
            .unwrap();
        let hdr1 = AudioFrameHeader {
            seq: 1,
            pts_us: 20_000,
            sample_rate: 48_000,
            channels: 1,
            codec: AudioCodec::Opus,
        };
        // Before enabling, incoming frames are dropped cleanly without activating mic.
        client
            .send_client_audio_frame(hdr1, Bytes::from_static(b"disabled-frame"))
            .await
            .unwrap();
        let drop_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < drop_deadline && mic.stats().dropped_disabled < 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(mic.stats().dropped_disabled, 1);
        assert_eq!(mic.stats().frames_received, 0);

        // Enable mic -> frames are received and counted accurately.
        client
            .send_control(&ControlMessage::AudioMicControl { mic_enabled: true })
            .await
            .unwrap();
        let en_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < en_deadline && !mic.is_enabled() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(mic.is_enabled());
        let hdr2 = AudioFrameHeader { seq: 2, ..hdr1 };
        client
            .send_client_audio_frame(hdr2, Bytes::from_static(b"opus-mic-payload"))
            .await
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && mic.stats().frames_received < 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let st = mic.stats();
        assert!(st.enabled);
        assert_eq!(st.frames_received, 1);
        assert_eq!(st.bytes_received, b"opus-mic-payload".len() as u64);
        assert_eq!(st.last_seq, 2);
        assert_eq!(st.last_sample_rate, 48_000);
        assert_eq!(st.last_channels, 1);

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        assert!(
            !mic.is_enabled(),
            "mic must reset to disabled on disconnect"
        );
        server.close();
    }

    #[tokio::test]
    async fn mutual_auth_enrolls_via_pairing_token_and_rotates_token() {
        let cert_dir = std::env::temp_dir().join(format!(
            "vela-win-mutual-auth-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&cert_dir);
        std::fs::create_dir_all(&cert_dir).unwrap();

        let server =
            Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), Some(&cert_dir)).unwrap());
        assert!(server.is_auth_enforced());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let initial_token = server.pairing_token();
        assert!(!initial_token.is_empty());

        let platform = Arc::new(MockPlatform::new());
        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());
        let server_bg = Arc::clone(&server);
        let plat_bg = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            run_server_loop(server_bg, plat_bg, status_tx).await;
        });

        let client_a_id = vela_transport::tls::ClientIdentity::generate_ephemeral().unwrap();
        let client_b_id = vela_transport::tls::ClientIdentity::generate_ephemeral().unwrap();

        // 1. Valid pairing_token enrolls client A and completes HelloAck.
        let (client_ok, _, _) = vela_transport::connect_direct_with_identity(
            addr,
            Some(&fp),
            &client_a_id,
            Duration::from_secs(3),
        )
        .await
        .expect("connect enrolled");
        client_ok
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Pixel 9".into(),
                width: 1920,
                height: 1080,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: Some(initial_token.clone()),
                client_id: Some("android-pixel9".into()),
            })
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(3), client_ok.recv_control())
                .await
                .expect("HelloAck timeout")
                .expect("HelloAck"),
            ControlMessage::HelloAck { .. }
        ));
        client_ok
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;

        // 2. Rotating pairing token invalidates the old token for un-enrolled client B.
        let rotated_token = server.rotate_pairing_token().unwrap();
        assert_ne!(rotated_token, initial_token);

        let (client_stale, _, _) = vela_transport::connect_direct_with_identity(
            addr,
            Some(&fp),
            &client_b_id,
            Duration::from_secs(3),
        )
        .await
        .expect("connect stale");
        let _ = client_stale
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Rogue Device".into(),
                width: 1920,
                height: 1080,
                scale: 1,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: Some(initial_token),
                client_id: Some("rogue".into()),
            })
            .await;
        assert!(
            tokio::time::timeout(Duration::from_secs(2), client_stale.recv_control())
                .await
                .map(|r| r.is_err())
                .unwrap_or(true),
            "old rotated pairing_token must be rejected for un-enrolled peer"
        );

        // 3. Previously enrolled client A reconnects without any pairing_token even after rotation.
        let (client_reconn, _, _) = vela_transport::connect_direct_with_identity(
            addr,
            Some(&fp),
            &client_a_id,
            Duration::from_secs(3),
        )
        .await
        .expect("reconnect enrolled");
        client_reconn
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Pixel 9".into(),
                width: 1920,
                height: 1080,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: Some("android-pixel9".into()),
            })
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(3), client_reconn.recv_control())
                .await
                .expect("reconnect HelloAck timeout")
                .expect("reconnect HelloAck"),
            ControlMessage::HelloAck { .. }
        ));
        client_reconn
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();

        server.close();
        srv_task.abort();
        let _ = std::fs::remove_dir_all(&cert_dir);
    }

    #[tokio::test]
    async fn hello_honors_saved_primary_display_target_without_creating_vdd() {
        let dir = std::env::temp_dir().join(format!(
            "vela-session-saved-primary-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(WorkspaceProfileStore::load(
            dir.join("workspace-profiles.json"),
        ));
        store.upsert(
            "MacBook Viewer",
            WorkspaceProfile {
                display_placement: "right".into(),
                target_refresh_hz: 120,
                color_mode: "auto".into(),
                preferred_scale: 2,
                preferred_display_target: Some("primary".into()),
                updated_at_epoch_sec: 500,
            },
        );

        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let mut platform_raw = MockPlatform::new();
        platform_raw.profile_store = Some(Arc::clone(&store));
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

        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "MacBook Viewer".into(),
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

        // Must open directly at native physical primary resolution (2560x1440, scale 1)
        // WITHOUT calling ensure_virtual_display!
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::HelloAck {
                display_width: 2560,
                display_height: 1440,
                scale: 1,
                orientation: Orientation::Landscape,
                ..
            }
        ));
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::HostCapabilities { .. }
        ));
        match client.recv_control().await.unwrap() {
            ControlMessage::HostDisplaysUpdate {
                displays,
                active_display_id,
                virtual_supported,
            } => {
                assert_eq!(active_display_id, "primary");
                assert!(virtual_supported);
                assert_eq!(displays.len(), 2);
                assert_eq!(displays[0].id, "virtual");
                assert_eq!(displays[1].id, "primary");
                assert_eq!((displays[1].width, displays[1].height), (2560, 1440));
            }
            other => {
                panic!("expected HostDisplaysUpdate right after HostCapabilities, got {other:?}")
            }
        }
        let _ = client.recv_control().await.unwrap(); // ScreenLockState

        let first_video = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            first_video,
            ReceivedMedia::Video { header, .. } if header.width == 2560 && header.height == 1440
        ));
        assert!(
            platform.vdd_specs.lock().unwrap().is_empty(),
            "saved primary target must NOT create or flash virtual display on Hello"
        );
        {
            let reqs = platform.video_requests.lock().unwrap();
            assert_eq!(reqs.len(), 1);
            assert_eq!(reqs[0].target_device_name.as_deref(), Some(r"\\.\DISPLAY1"));
        }

        // Rotating client or adjusting refresh rate while on physical primary MUST NOT create VDD
        // or mutate physical resolution.
        client
            .send_control(&ControlMessage::SetOrientation {
                orientation: Orientation::Portrait,
                width: 1260,
                height: 2800,
                scale: 2,
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged {
                width: 2560,
                height: 1440,
                scale: 1,
                orientation: Orientation::Landscape,
                ..
            }
        ));
        client
            .send_control(&ControlMessage::RefreshRateControl { target_hz: 90 })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(
            platform.vdd_specs.lock().unwrap().is_empty(),
            "SetOrientation and RefreshRateControl in physical mode must never call ensure_virtual_display"
        );
        assert_eq!(
            platform
                .video_control
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .target_fps(),
            90
        );

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        assert_eq!(
            store
                .get("MacBook Viewer")
                .unwrap()
                .preferred_display_target
                .as_deref(),
            Some("primary")
        );
        server.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn live_display_target_switching_tears_down_vdd_safely_and_rebinds_bounds() {
        let dir = std::env::temp_dir().join(format!(
            "vela-session-live-target-switch-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(WorkspaceProfileStore::load(
            dir.join("workspace-profiles.json"),
        ));

        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let mut platform_raw = MockPlatform::new();
        platform_raw.profile_store = Some(Arc::clone(&store));
        platform_raw
            .monitors
            .lock()
            .unwrap()
            .push(MonitorDescriptor {
                device_name: r"\\.\DISPLAY3".into(),
                adapter_string: "LG Side Monitor".into(),
                is_primary: false,
                is_virtual: false,
                left: -1920,
                top: 0,
                width: 1920,
                height: 1080,
                scale: 1,
                refresh_hz: 60,
            });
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

        // 1. Start on `"virtual"` (1260x2800 Portrait).
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Pixel Fold".into(),
                width: 1260,
                height: 2800,
                scale: 2,
                orientation: Orientation::Portrait,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: Some("pixel-fold-01".into()),
            })
            .await
            .unwrap();
        let _ = client.recv_control().await.unwrap(); // HelloAck
        let _ = client.recv_control().await.unwrap(); // HostCapabilities
        match client.recv_control().await.unwrap() {
            ControlMessage::HostDisplaysUpdate {
                displays,
                active_display_id,
                virtual_supported,
            } => {
                assert_eq!(active_display_id, "virtual");
                assert!(virtual_supported);
                assert_eq!(displays.len(), 3);
                assert_eq!(displays[0].id, "virtual");
                assert_eq!(displays[1].id, "primary");
                assert_eq!(displays[2].id, r"physical:\\.\DISPLAY3");
            }
            other => panic!("expected HostDisplaysUpdate, got {other:?}"),
        }
        let _ = client.recv_control().await.unwrap(); // ScreenLockState
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();

        // Tap on virtual display maps bounds strictly to `\\.\DISPLAY2` (2560, 1440, 1260, 2800).
        client
            .send_control(&ControlMessage::Input(InputEvent::SemanticTap {
                x_norm: 0.5,
                y_norm: 0.5,
            }))
            .await
            .unwrap();
        let _ = client.recv_control().await.unwrap(); // TextInputFocus
        assert_eq!(
            platform.focus_probes.lock().unwrap().last().unwrap().2,
            (2560, 1440, 1260, 2800)
        );

        platform.call_trace.lock().unwrap().clear();

        // 2. Switch live `virtual -> primary`:
        // Must stop capture first, call `restore_virtual_display` THEN `return_all_windows`,
        // emit `DisplayChanged` + `HostDisplaysUpdate(primary)`, and restart capture on `\\.\DISPLAY1`.
        client
            .send_control(&ControlMessage::DisplayTargetControl {
                target: "primary".into(),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged {
                width: 2560,
                height: 1440,
                scale: 1,
                orientation: Orientation::Landscape,
                ..
            }
        ));
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::HostDisplaysUpdate {
                ref active_display_id,
                virtual_supported: true,
                ref displays,
            } if active_display_id == "primary" && displays.len() == 3
        ));
        let primary_video = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            primary_video,
            ReceivedMedia::Video { header, .. } if header.width == 2560 && header.height == 1440
        ));
        assert_eq!(
            *platform.call_trace.lock().unwrap(),
            vec![
                "restore_vdd(video_stopped=Some(true))".to_string(),
                "return_all_windows(video_stopped=Some(true))".to_string(),
                r"start_video:\\.\DISPLAY1:2560x1440".to_string(),
            ]
        );
        assert_eq!(platform.vdd_specs.lock().unwrap().len(), 1);
        assert_eq!(
            store
                .get("pixel-fold-01")
                .unwrap()
                .preferred_display_target
                .as_deref(),
            Some("primary")
        );

        // Tap on primary monitor maps bounds strictly to `\\.\DISPLAY1` (0, 0, 2560, 1440).
        client
            .send_control(&ControlMessage::Input(InputEvent::SemanticTap {
                x_norm: 0.5,
                y_norm: 0.5,
            }))
            .await
            .unwrap();
        let _ = client.recv_control().await.unwrap(); // TextInputFocus
        assert_eq!(
            platform.focus_probes.lock().unwrap().last().unwrap().2,
            (0, 0, 2560, 1440)
        );

        platform.call_trace.lock().unwrap().clear();

        // 3. Switch live `primary -> physical:\\.\DISPLAY3` (negative-origin secondary physical monitor):
        // Zero VDD calls, zero extra restore calls, bounds map strictly to (-1920, 0, 1920, 1080).
        client
            .send_control(&ControlMessage::DisplayTargetControl {
                target: r"physical:\\.\DISPLAY3".into(),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged {
                width: 1920,
                height: 1080,
                scale: 1,
                orientation: Orientation::Landscape,
                ..
            }
        ));
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::HostDisplaysUpdate {
                ref active_display_id,
                ..
            } if active_display_id == r"physical:\\.\DISPLAY3"
        ));
        let sec_video = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            sec_video,
            ReceivedMedia::Video { header, .. } if header.width == 1920 && header.height == 1080
        ));
        assert_eq!(
            *platform.call_trace.lock().unwrap(),
            vec![r"start_video:\\.\DISPLAY3:1920x1080".to_string()]
        );

        client
            .send_control(&ControlMessage::Input(InputEvent::SemanticTap {
                x_norm: 0.5,
                y_norm: 0.5,
            }))
            .await
            .unwrap();
        let _ = client.recv_control().await.unwrap(); // TextInputFocus
        assert_eq!(
            platform.focus_probes.lock().unwrap().last().unwrap().2,
            (-1920, 0, 1920, 1080)
        );

        platform.call_trace.lock().unwrap().clear();

        // 4. Switch live `physical:\\.\DISPLAY3 -> virtual`:
        // Stops capture first, calls `ensure_virtual_display`, emits `DisplayChanged` +
        // `HostDisplaysUpdate(virtual)`, and restarts capture on `\\.\DISPLAY2`.
        client
            .send_control(&ControlMessage::DisplayTargetControl {
                target: "virtual".into(),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged {
                width: 1260,
                height: 2800,
                scale: 2,
                orientation: Orientation::Portrait,
                ..
            }
        ));
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::HostDisplaysUpdate {
                ref active_display_id,
                ..
            } if active_display_id == "virtual"
        ));
        let virt_video = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            virt_video,
            ReceivedMedia::Video { header, .. } if header.width == 1260 && header.height == 2800
        ));
        assert_eq!(
            *platform.call_trace.lock().unwrap(),
            vec![
                "ensure_vdd:1260x2800(video_stopped=Some(true))".to_string(),
                r"start_video:\\.\DISPLAY2:1260x2800".to_string(),
            ]
        );
        assert_eq!(
            store
                .get("pixel-fold-01")
                .unwrap()
                .preferred_display_target
                .as_deref(),
            Some("virtual")
        );

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn video_stream_control_warm_standby_stops_capture_keeps_ping_and_resumes_cleanly() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let platform = Arc::new(MockPlatform::new());
        let (status_tx, status_rx) = watch::channel(SessionStatusSnapshot::default());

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
                client_name: "MultiHost Tablet".into(),
                width: 2560,
                height: 1600,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        let _ = client.recv_control().await.unwrap(); // HelloAck
        let _ = client.recv_control().await.unwrap(); // HostCapabilities
        let _ = client.recv_control().await.unwrap(); // HostDisplaysUpdate
        let _ = client.recv_control().await.unwrap(); // ScreenLockState
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();

        client
            .send_control(&ControlMessage::ClientCapabilities {
                max_refresh_hz: 120,
                form_factor: "tablet".into(),
                display_placement: "right".into(),
                supports_hevc_10bit: true,
                supports_hevc_444: false,
                supports_client_cursor: true,
                supports_stylus: true,
                supports_client_mic: false,
                color_primaries: None,
                color_transfer: None,
            })
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
            .await
            .unwrap()
            .unwrap();
        assert!(platform.cursor_on.load(Ordering::SeqCst));
        assert_eq!(platform.video_requests.lock().unwrap().len(), 1);

        // 1. Enter warm standby (`paused: true`):
        // Capture & cursor polling drop to 0, while QUIC session, Ping/Pong, and VDD remain alive.
        client
            .send_control(&ControlMessage::VideoStreamControl { paused: true })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 777_000 })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::Pong {
                ts_us: 777_000,
                fps: 0,
                bitrate_kbps: 0,
                ..
            }
        ));
        let warm_ctrl = platform
            .video_control
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .clone();
        assert!(
            warm_ctrl.is_paused() && !warm_ctrl.is_stopped(),
            "active video capture must enter warm-paused state immediately on VideoStreamControl(paused=true)"
        );
        assert!(
            !platform.cursor_on.load(Ordering::SeqCst),
            "cursor tracker must pause during warm standby"
        );
        assert_eq!(status_rx.borrow().bitrate_kbps, 0);
        assert_eq!(
            platform.vdd_restored_count.load(Ordering::SeqCst),
            0,
            "warm standby must keep virtual display alive without tearing it down"
        );

        // 2. While paused, display target & color quality changes tear down the stale warm capture
        // and emit control messages cleanly WITHOUT restarting video capture prematurely!
        client
            .send_control(&ControlMessage::DisplayTargetControl {
                target: "primary".into(),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged {
                width: 2560,
                height: 1440,
                ..
            }
        ));
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::HostDisplaysUpdate {
                ref active_display_id,
                ..
            } if active_display_id == "primary"
        ));
        assert!(
            warm_ctrl.is_stopped(),
            "DisplayTargetControl must tear down warm-paused capture when topology changes"
        );

        client
            .send_control(&ControlMessage::VideoQualityControl {
                color_mode: "10bit_420".into(),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged {
                width: 2560,
                height: 1440,
                color_primaries: Some(ref p),
                color_transfer: Some(ref t),
                ..
            } if p == "bt709" && t == "sdr"
        ));
        assert_eq!(
            platform.video_requests.lock().unwrap().len(),
            1,
            "changes while paused must NOT restart capture until paused=false"
        );

        // 3. Resume from warm standby (`paused: false`):
        // Capture restarts immediately with the updated primary display + 10-bit HDR + 120fps settings
        // and emits a fresh IDR keyframe!
        client
            .send_control(&ControlMessage::VideoStreamControl { paused: false })
            .await
            .unwrap();
        let resumed_video = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("resumed video frame timeout")
            .expect("resumed video frame");
        assert!(matches!(
            resumed_video,
            ReceivedMedia::Video { header, .. }
                if header.is_keyframe() && header.width == 2560 && header.height == 1440
        ));
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
            .await
            .expect("resumed cursor update timeout")
            .expect("resumed cursor update");
        assert!(platform.cursor_on.load(Ordering::SeqCst));
        assert!(status_rx.borrow().bitrate_kbps >= 2_000);
        {
            let reqs = platform.video_requests.lock().unwrap();
            assert_eq!(reqs.len(), 2);
            let latest = reqs.last().unwrap();
            assert_eq!(latest.width, 2560);
            assert_eq!(latest.height, 1440);
            assert_eq!(latest.fps, 120);
            assert_eq!(latest.color_mode, VideoColorMode::Hdr10Bit420);
            assert_eq!(latest.target_device_name.as_deref(), Some(r"\\.\DISPLAY1"));
        }

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
    }

    #[tokio::test]
    async fn display_thumbnails_request_runs_off_control_loop_and_returns_canonical_previews() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let platform = Arc::new(MockPlatform::new());
        platform.display_thumb_delay_ms.store(120, Ordering::SeqCst);
        platform.monitors.lock().unwrap().push(MonitorDescriptor {
            device_name: r"\\.\DISPLAY3".into(),
            adapter_string: "LG UltraGear".into(),
            is_primary: false,
            is_virtual: false,
            left: -1920,
            top: 0,
            width: 1920,
            height: 1080,
            scale: 1,
            refresh_hz: 120,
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

        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "vivo QuickSwitcher".into(),
                width: 2560,
                height: 1600,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        let _ = client.recv_control().await.unwrap(); // HelloAck
        let _ = client.recv_control().await.unwrap(); // HostCapabilities
        let _ = client.recv_control().await.unwrap(); // HostDisplaysUpdate
        let _ = client.recv_control().await.unwrap(); // ScreenLockState
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();

        // Fire DisplayThumbnailsRequest (120ms GDI work on spawn_blocking) followed immediately by Ping.
        client
            .send_control(&ControlMessage::DisplayThumbnailsRequest {
                max_width: 384,
                max_height: 240,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;
        client
            .send_control(&ControlMessage::Ping { ts_us: 901_000 })
            .await
            .unwrap();

        // Pong MUST arrive BEFORE DisplayThumbnailsResponse, proving the control loop never stalls!
        let first = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(first, ControlMessage::Pong { ts_us: 901_000, .. }),
            "expected Pong before DisplayThumbnailsResponse, got {first:?}"
        );

        let second = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .unwrap()
            .unwrap();
        let ControlMessage::DisplayThumbnailsResponse { thumbnails } = second else {
            panic!("expected DisplayThumbnailsResponse, got {second:?}");
        };
        assert_eq!(thumbnails.len(), 3);
        assert_eq!(thumbnails[0].display_id, "virtual");
        assert_eq!((thumbnails[0].width, thumbnails[0].height), (384, 240));
        assert_eq!(thumbnails[1].display_id, "primary");
        assert_eq!((thumbnails[1].width, thumbnails[1].height), (384, 216));
        assert_eq!(thumbnails[2].display_id, r"physical:\\.\DISPLAY3");
        assert_eq!((thumbnails[2].width, thumbnails[2].height), (384, 216));
        for entry in &thumbnails {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(&entry.jpeg_base64)
                .expect("valid base64 thumbnail");
            #[cfg(windows)]
            assert!(crate::png_util::is_valid_jpeg_bytes(&decoded));
            #[cfg(not(windows))]
            assert_eq!(&decoded[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        }

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
    }

    #[tokio::test]
    async fn video_stream_control_warm_pause_resumes_same_capture_control_and_expires_after_grace()
    {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let platform = Arc::new(MockPlatform::new());
        platform
            .emit_keyframes_on_resume
            .store(true, Ordering::SeqCst);
        let (status_tx, status_rx) = watch::channel(SessionStatusSnapshot::default());

        let server_ref = Arc::clone(&server);
        let plat_ref = Arc::clone(&platform);
        // Use a 400ms warm-pause grace window so busy 2-vCPU CI runners never spuriously expire
        // part 1 while still verifying automatic 0-footprint idle teardown past the grace window.
        let srv_task = tokio::spawn(async move {
            let sess = Arc::new(server_ref.accept().await.expect("accept"));
            handle_session_with_grace(sess, plat_ref, status_tx, Duration::from_millis(400))
                .await
                .unwrap();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect");

        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "WarmResume Phone".into(),
                width: 2560,
                height: 1600,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        let _ = client.recv_control().await.unwrap(); // HelloAck
        let _ = client.recv_control().await.unwrap(); // HostCapabilities
        let _ = client.recv_control().await.unwrap(); // HostDisplaysUpdate
        let _ = client.recv_control().await.unwrap(); // ScreenLockState
        let first_media = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            first_media,
            ReceivedMedia::Video { header, .. } if header.gop_id == 1 && header.is_keyframe()
        ));

        client
            .send_control(&ControlMessage::ClientCapabilities {
                max_refresh_hz: 120,
                form_factor: "phone".into(),
                display_placement: "corner".into(),
                supports_hevc_10bit: true,
                supports_hevc_444: false,
                supports_client_cursor: true,
                supports_stylus: false,
                supports_client_mic: false,
                color_primaries: None,
                color_transfer: None,
            })
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
            .await
            .unwrap()
            .unwrap();

        let initial_ctrl = platform
            .video_control
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .clone();
        let kf_gen_before = initial_ctrl.keyframe_generation();
        assert_eq!(platform.video_requests.lock().unwrap().len(), 1);

        // 1. Pause & resume WITHIN the warm grace window:
        // Must reuse the EXACT SAME `CaptureControl` (NO cold start_video_session!) and emit IDR!
        client
            .send_control(&ControlMessage::VideoStreamControl { paused: true })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 111_000 })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::Pong {
                ts_us: 111_000,
                fps: 0,
                bitrate_kbps: 0,
                ..
            }
        ));
        assert!(initial_ctrl.is_paused());
        assert!(!initial_ctrl.is_stopped());
        assert!(!platform.cursor_on.load(Ordering::SeqCst));
        assert_eq!(status_rx.borrow().bitrate_kbps, 0);

        client
            .send_control(&ControlMessage::VideoStreamControl { paused: false })
            .await
            .unwrap();
        let warm_resumed = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("warm resumed IDR frame timeout")
            .expect("warm resumed IDR frame");
        assert!(matches!(
            warm_resumed,
            ReceivedMedia::Video { header, .. } if header.gop_id == 2 && header.is_keyframe()
        ));
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
            .await
            .unwrap()
            .unwrap();

        let ctrl_after_warm = platform
            .video_control
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .clone();
        assert!(
            Arc::ptr_eq(&initial_ctrl, &ctrl_after_warm),
            "warm resume within grace window must reuse the same hot CaptureControl without cold restart"
        );
        assert_eq!(
            platform.video_requests.lock().unwrap().len(),
            1,
            "warm resume must NOT call start_video_session again"
        );
        assert!(!ctrl_after_warm.is_paused());
        assert!(!ctrl_after_warm.is_stopped());
        assert_eq!(ctrl_after_warm.keyframe_generation(), kf_gen_before + 1);
        assert!(platform.cursor_on.load(Ordering::SeqCst));
        assert!(status_rx.borrow().bitrate_kbps >= 2_000);

        // 2. Pause BEYOND the warm grace window (>400ms):
        // Grace timer tears down capture to true 0 idle footprint, and subsequent resume cold-restarts cleanly.
        client
            .send_control(&ControlMessage::VideoStreamControl { paused: true })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(520)).await;
        assert!(
            initial_ctrl.is_stopped(),
            "expired warm-pause grace timer must stop capture for 0 idle footprint"
        );
        // Ping/Pong still stays responsive after grace teardown!
        client
            .send_control(&ControlMessage::Ping { ts_us: 222_000 })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::Pong {
                ts_us: 222_000,
                fps: 0,
                bitrate_kbps: 0,
                ..
            }
        ));

        client
            .send_control(&ControlMessage::VideoStreamControl { paused: false })
            .await
            .unwrap();
        let cold_resumed = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("cold resumed IDR frame timeout")
            .expect("cold resumed IDR frame");
        assert!(matches!(
            cold_resumed,
            ReceivedMedia::Video { header, .. } if header.gop_id == 3 && header.is_keyframe()
        ));
        assert_eq!(platform.video_requests.lock().unwrap().len(), 2);
        let ctrl_after_cold = platform
            .video_control
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .clone();
        assert!(!Arc::ptr_eq(&initial_ctrl, &ctrl_after_cold));

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
    }

    #[test]
    fn golden_control_vectors_match_windows_session_and_vela_domain() {
        #[derive(serde::Deserialize)]
        struct GoldenFile {
            schema_version: String,
            vectors: Vec<GoldenVector>,
        }
        #[derive(serde::Deserialize)]
        struct GoldenVector {
            name: String,
            legacy_json: Option<String>,
            canonical_json: String,
            expected_discriminant: u8,
        }

        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../core/vela-protocol/tests/golden_control_vectors.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let golden: GoldenFile = serde_json::from_str(&raw).expect("valid golden JSON");
        assert_eq!(golden.schema_version, "0.8.0");
        assert!(
            golden.vectors.len() >= 74,
            "expected >=74 golden vectors covering 59 ControlMessage discriminants + 8 InputEvents, got {}",
            golden.vectors.len()
        );

        let mut dedup = ClipboardDedup::default();
        let mic = ClientMicReceiver::new();
        let mut seen_discriminants = HashSet::<u8>::new();
        let mut saw_mic = false;
        let mut saw_file_offer = false;
        let mut saw_host_displays = false;
        let mut saw_display_target = false;
        let mut saw_video_stream_control = false;
        let mut saw_display_thumbnails_req = false;
        let mut saw_display_thumbnails_resp = false;
        let mut saw_gamepad_connect = false;
        let mut saw_gamepad_disconnect = false;
        let mut saw_gamepad_status = false;
        let mut saw_gamepad_rumble = false;

        for v in &golden.vectors {
            let msg: ControlMessage = serde_json::from_str(&v.canonical_json)
                .unwrap_or_else(|e| panic!("vector '{}' canonical decode failed: {e}", v.name));
            let reencoded = serde_json::to_string(&msg).unwrap();
            assert_eq!(
                reencoded, v.canonical_json,
                "vector '{}' JSON roundtrip mismatch",
                v.name
            );

            if let Some(ref legacy) = v.legacy_json {
                let legacy_msg: ControlMessage = serde_json::from_str(legacy)
                    .unwrap_or_else(|e| panic!("vector '{}' legacy decode failed: {e}", v.name));
                assert_eq!(
                    legacy_msg, msg,
                    "vector '{}' legacy JSON must decode to canonical ControlMessage",
                    v.name
                );
            }

            let wire = vela_protocol::encode_control(&msg).expect("postcard encode");
            assert_eq!(
                wire[4], v.expected_discriminant,
                "vector '{}' postcard discriminant drift",
                v.name
            );
            seen_discriminants.insert(v.expected_discriminant);
            let decoded = vela_protocol::decode_control(&wire[4..]).expect("postcard decode");
            assert_eq!(decoded, msg);

            match msg {
                ControlMessage::Hello {
                    client_name,
                    client_id,
                    ..
                } => {
                    let key_src = client_id.as_deref().unwrap_or(&client_name);
                    assert!(normalize_client_key(key_src).is_some());
                }
                ControlMessage::FileOffer { filename, .. } => {
                    saw_file_offer = true;
                    assert_eq!(
                        sanitize_offer_filename(&filename).as_deref(),
                        Some(vela_domain::sanitize_filename(&filename).as_str())
                    );
                }
                ControlMessage::ClipboardPush { text } => {
                    assert!(dedup.record_text(&text));
                    assert!(!dedup.record_text(&text));
                }
                ControlMessage::DisplayPlacementControl { placement } => {
                    assert_eq!(
                        DisplayPlacement::from_wire(&placement).wire_value(),
                        placement
                    );
                }
                ControlMessage::VideoQualityControl { color_mode } => {
                    assert_eq!(VideoColorMode::from_wire(&color_mode).as_wire(), color_mode);
                }
                ControlMessage::AudioMicControl { mic_enabled } => {
                    saw_mic = true;
                    mic.set_enabled(mic_enabled);
                    assert_eq!(mic.is_enabled(), mic_enabled);
                }
                ControlMessage::HostDisplaysUpdate {
                    displays,
                    active_display_id,
                    virtual_supported,
                } => {
                    saw_host_displays = true;
                    assert!(virtual_supported);
                    assert!(displays.iter().any(|d| d.id == active_display_id));
                }
                ControlMessage::DisplayTargetControl { target } => {
                    saw_display_target = true;
                    assert_eq!(
                        sanitize_display_target(&target).as_deref(),
                        Some(target.as_str())
                    );
                }
                ControlMessage::VideoStreamControl { paused } => {
                    saw_video_stream_control = true;
                    assert!(paused);
                }
                ControlMessage::DisplayThumbnailsRequest {
                    max_width,
                    max_height,
                } => {
                    saw_display_thumbnails_req = true;
                    assert_eq!((max_width, max_height), (384, 240));
                }
                ControlMessage::DisplayThumbnailsResponse { thumbnails } => {
                    saw_display_thumbnails_resp = true;
                    assert_eq!(thumbnails.len(), 1);
                    assert_eq!(thumbnails[0].display_id, "primary");
                    assert_eq!((thumbnails[0].width, thumbnails[0].height), (384, 216));
                }
                ControlMessage::GamepadConnect { slot, kind, .. } => {
                    saw_gamepad_connect = true;
                    assert!(slot < vela_protocol::GAMEPAD_MAX_SLOTS);
                    assert!(matches!(
                        kind,
                        GamepadKind::Xbox360 | GamepadKind::DualShock4
                    ));
                }
                ControlMessage::GamepadDisconnect { slot } => {
                    saw_gamepad_disconnect = true;
                    assert!(slot < vela_protocol::GAMEPAD_MAX_SLOTS);
                }
                ControlMessage::GamepadStatus { slot, .. } => {
                    saw_gamepad_status = true;
                    assert!(slot < vela_protocol::GAMEPAD_MAX_SLOTS);
                }
                ControlMessage::GamepadRumble { slot, .. } => {
                    saw_gamepad_rumble = true;
                    assert!(slot < vela_protocol::GAMEPAD_MAX_SLOTS);
                }
                ControlMessage::LiveSessionControl { .. }
                | ControlMessage::LiveSessionEvent { .. }
                | ControlMessage::WindowLocationsRequest { .. }
                | ControlMessage::WindowLocationsResponse { .. }
                | ControlMessage::MoveWindowToDisplay { .. }
                | ControlMessage::RtcMediaCapabilities { .. } => {}
                _ => {}
            }
        }
        assert_eq!(seen_discriminants.len(), 60);
        for d in 0u8..=59 {
            assert!(
                seen_discriminants.contains(&d),
                "missing golden discriminant {d}"
            );
        }
        assert!(
            saw_mic
                && saw_file_offer
                && saw_host_displays
                && saw_display_target
                && saw_video_stream_control
                && saw_display_thumbnails_req
                && saw_display_thumbnails_resp
                && saw_gamepad_connect
                && saw_gamepad_disconnect
                && saw_gamepad_status
                && saw_gamepad_rumble
        );
    }

    #[tokio::test]
    async fn session_teardown_restores_vdd_before_returning_windows_and_coordinates_exit() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::new());
        // Simulate a slow external window taking 250ms to return; VDD restore MUST still execute FIRST!
        platform
            .return_windows_delay_ms
            .store(250, Ordering::SeqCst);
        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());
        let control = SessionControlHandle::new();

        let srv_bg = Arc::clone(&server);
        let plat_bg = Arc::clone(&platform);
        let ctrl_bg = control.clone();
        let loop_task = tokio::spawn(async move {
            run_server_loop_with_control(srv_bg, plat_bg, status_tx, ctrl_bg).await;
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "TeardownClient".into(),
                width: 1920,
                height: 1080,
                scale: 1,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        // Wait for HelloAck so session is fully active.
        loop {
            if matches!(
                client.recv_control().await.unwrap(),
                ControlMessage::HelloAck { .. }
            ) {
                break;
            }
        }
        platform.call_trace.lock().unwrap().clear();

        // Trigger coordinated exit teardown from outside the session task (mirrors main.rs shutdown).
        server.close();
        let ctrl_wait = control.clone();
        let t0 = Instant::now();
        let finished = tokio::task::spawn_blocking(move || {
            ctrl_wait.disconnect_and_wait_teardown(Duration::from_secs(2))
        })
        .await
        .unwrap();
        assert!(finished, "coordinated teardown must complete within 2s");
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "teardown must complete well inside 3s SCM shutdown cap"
        );

        let trace = platform.call_trace.lock().unwrap().clone();
        let vdd_idx = trace
            .iter()
            .position(|e| e.starts_with("restore_vdd"))
            .expect("restore_vdd must run on teardown");
        let win_idx = trace
            .iter()
            .position(|e| e.starts_with("return_all_windows"))
            .expect("return_all_windows must run on teardown");
        assert!(
            vdd_idx < win_idx,
            "VDD topology MUST be restored BEFORE returning windows; got {trace:?}"
        );

        client.close();
        let _ = tokio::time::timeout(Duration::from_secs(1), loop_task).await;

        // Verify ActiveSessionGuard clears `in_session` even if the server loop task is aborted
        // mid-session (never stalling `disconnect_and_wait_teardown`).
        let server2 = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr2 = server2.local_addr().unwrap();
        let fp2 = server2.fingerprint_hex();
        let platform2 = Arc::new(MockPlatform::new());
        let (status_tx2, _status_rx2) = watch::channel(SessionStatusSnapshot::default());
        let control2 = SessionControlHandle::new();
        let srv2_bg = Arc::clone(&server2);
        let plat2_bg = Arc::clone(&platform2);
        let ctrl2_bg = control2.clone();
        let abortable_task = tokio::spawn(async move {
            run_server_loop_with_control(srv2_bg, plat2_bg, status_tx2, ctrl2_bg).await;
        });
        let (client2, _, _) = connect_race(&[addr2], Some(&fp2), Duration::from_secs(3))
            .await
            .unwrap();
        client2
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "AbortGuardClient".into(),
                width: 1920,
                height: 1080,
                scale: 1,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        loop {
            if matches!(
                client2.recv_control().await.unwrap(),
                ControlMessage::HelloAck { .. }
            ) {
                break;
            }
        }
        abortable_task.abort();
        let _ = abortable_task.await;
        let cleared = tokio::task::spawn_blocking(move || {
            control2.disconnect_and_wait_teardown(Duration::from_millis(500))
        })
        .await
        .unwrap();
        assert!(
            cleared,
            "ActiveSessionGuard must clear in_session on task abort"
        );
        client2.close();
        server2.close();
    }

    #[tokio::test]
    async fn winlogon_unlock_typing_cancels_on_lock_flip_and_on_session_disconnect() {
        // 1. Lock state flips locked -> unlocked mid-unlock typing: must cancel immediately!
        {
            let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
            let addr = server.local_addr().unwrap();
            let fp = server.fingerprint_hex();
            let platform = Arc::new(MockPlatform::new());
            *platform.initial_lock.lock().unwrap() = LockStateSnapshot {
                state: crate::lock_screen::DesktopState::Locked,
                locked: true,
                secure_desktop: true,
                desktop_name: "Winlogon".into(),
                service_unlock_available: true,
                suggested_username: "Alice".into(),
            };
            platform.unlock_typing_delay_ms.store(600, Ordering::SeqCst);

            let (status_tx, _rx) = watch::channel(SessionStatusSnapshot::default());
            let srv_bg = Arc::clone(&server);
            let plat_bg = Arc::clone(&platform);
            let srv_task = tokio::spawn(async move {
                let sess = Arc::new(srv_bg.accept().await.unwrap());
                let _ = handle_session(sess, plat_bg, status_tx).await;
            });

            let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                .await
                .unwrap();
            client
                .send_control(&ControlMessage::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    client_name: "UnlockCancelClient".into(),
                    width: 1920,
                    height: 1080,
                    scale: 1,
                    orientation: Orientation::Landscape,
                    prefer_codec: VideoCodec::Hevc,
                    pairing_token: None,
                    client_id: None,
                })
                .await
                .unwrap();
            // Drain until initial ScreenLockState(locked=true) is delivered and lock_tx is wired.
            loop {
                if matches!(
                    client.recv_control().await.unwrap(),
                    ControlMessage::ScreenLockState { locked: true, .. }
                ) {
                    break;
                }
            }

            // Start unlock password typing while locked.
            client
                .send_control(&ControlMessage::Input(InputEvent::TextCommit {
                    text: "TopSecretPassword!".into(),
                    bracketed_paste_if_multiline: false,
                }))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(60)).await;

            // Physical user unlocks Windows -> lock monitor sends locked=false!
            let lock_tx = platform.lock_tx.lock().unwrap().clone().unwrap();
            lock_tx.send(LockStateSnapshot::default()).await.unwrap();

            let deadline = Instant::now() + Duration::from_secs(2);
            while platform.unlock_cancelled_count.load(Ordering::SeqCst) == 0
                && Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(
                platform.unlock_cancelled_count.load(Ordering::SeqCst),
                1,
                "unlock thread must be cancelled immediately when lock state flips to unlocked"
            );
            assert!(
                platform.unlock_texts.lock().unwrap().is_empty(),
                "cancelled unlock must NEVER finish typing onto Default desktop"
            );

            client.close();
            server.close();
            let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
        }

        // 2. Session disconnects mid-unlock typing: must cancel immediately!
        {
            let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
            let addr = server.local_addr().unwrap();
            let fp = server.fingerprint_hex();
            let platform = Arc::new(MockPlatform::new());
            *platform.initial_lock.lock().unwrap() = LockStateSnapshot {
                state: crate::lock_screen::DesktopState::Locked,
                locked: true,
                secure_desktop: true,
                desktop_name: "Winlogon".into(),
                service_unlock_available: true,
                suggested_username: "Alice".into(),
            };
            platform.unlock_typing_delay_ms.store(600, Ordering::SeqCst);

            let (status_tx, _rx) = watch::channel(SessionStatusSnapshot::default());
            let srv_bg = Arc::clone(&server);
            let plat_bg = Arc::clone(&platform);
            let srv_task = tokio::spawn(async move {
                let sess = Arc::new(srv_bg.accept().await.unwrap());
                let _ = handle_session(sess, plat_bg, status_tx).await;
            });

            let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                .await
                .unwrap();
            client
                .send_control(&ControlMessage::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    client_name: "DisconnectCancelClient".into(),
                    width: 1920,
                    height: 1080,
                    scale: 1,
                    orientation: Orientation::Landscape,
                    prefer_codec: VideoCodec::Hevc,
                    pairing_token: None,
                    client_id: None,
                })
                .await
                .unwrap();
            loop {
                if matches!(
                    client.recv_control().await.unwrap(),
                    ControlMessage::ScreenLockState { locked: true, .. }
                ) {
                    break;
                }
            }

            client
                .send_control(&ControlMessage::Input(InputEvent::TextCommit {
                    text: "AnotherSecret!".into(),
                    bracketed_paste_if_multiline: false,
                }))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(60)).await;

            // Disconnect session mid-unlock typing.
            client.close();

            let deadline = Instant::now() + Duration::from_secs(2);
            while platform.unlock_cancelled_count.load(Ordering::SeqCst) == 0
                && Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(
                platform.unlock_cancelled_count.load(Ordering::SeqCst),
                1,
                "unlock thread must be cancelled immediately on session disconnect"
            );
            assert!(
                platform.unlock_texts.lock().unwrap().is_empty(),
                "cancelled unlock must NEVER finish typing after disconnect"
            );

            server.close();
            let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
        }
    }

    #[tokio::test]
    async fn single_flight_coalesces_overlapping_display_and_window_thumbnail_requests() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let platform = Arc::new(MockPlatform::new());
        platform.display_thumb_delay_ms.store(90, Ordering::SeqCst);
        platform.window_thumb_delay_ms.store(90, Ordering::SeqCst);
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
                client_name: "CoalesceClient".into(),
                width: 1920,
                height: 1080,
                scale: 1,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        for _ in 0..4 {
            let _ = client.recv_control().await.unwrap();
        }

        // 1. Burst 4 identical DisplayThumbnailsRequest while flight #1 is busy (90ms):
        //    must stay strictly single-flight (max_concurrent == 1) and collapse to 1 capture!
        for _ in 0..4 {
            client
                .send_control(&ControlMessage::DisplayThumbnailsRequest {
                    max_width: 384,
                    max_height: 240,
                })
                .await
                .unwrap();
        }
        let disp_resp = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            disp_resp,
            ControlMessage::DisplayThumbnailsResponse { thumbnails } if !thumbnails.is_empty()
        ));
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(
            platform.display_thumb_max_concurrent.load(Ordering::SeqCst),
            1
        );
        assert_eq!(
            platform.display_thumb_calls.load(Ordering::SeqCst),
            1,
            "identical overlapping DisplayThumbnailsRequest burst must coalesce into 1 flight"
        );

        // 2. Burst 3 overlapping WindowThumbnailsRequest with changing dimensions:
        //    must stay strictly single-flight (max_concurrent == 1), run at most 2 captures
        //    (the in-flight one + 1 coalesced latest), and deliver the latest (480x360) result!
        client
            .send_control(&ControlMessage::WindowThumbnailsRequest {
                max_width: 320,
                max_height: 240,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        client
            .send_control(&ControlMessage::WindowThumbnailsRequest {
                max_width: 400,
                max_height: 300,
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::WindowThumbnailsRequest {
                max_width: 480,
                max_height: 360,
            })
            .await
            .unwrap();

        let w1 = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .unwrap()
            .unwrap();
        let w2 = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            w1,
            ControlMessage::WindowThumbnailsResponse { ref thumbnails }
                if thumbnails.len() == 1 && (thumbnails[0].width, thumbnails[0].height) == (320, 240)
        ));
        assert!(matches!(
            w2,
            ControlMessage::WindowThumbnailsResponse { ref thumbnails }
                if thumbnails.len() == 1 && (thumbnails[0].width, thumbnails[0].height) == (480, 360)
        ));
        assert_eq!(
            platform.window_thumb_max_concurrent.load(Ordering::SeqCst),
            1
        );
        assert_eq!(
            platform.window_thumb_calls.load(Ordering::SeqCst),
            2,
            "3 overlapping WindowThumbnailsRequest with changing sizes must coalesce middle request"
        );

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
    }

    #[tokio::test]
    async fn client_capabilities_override_restored_profile_and_skip_redundant_helloack_restarts() {
        let dir = std::env::temp_dir().join(format!(
            "vela-session-non-trapping-profile-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(WorkspaceProfileStore::load(
            dir.join("workspace-profiles.json"),
        ));
        store.upsert(
            "TabletClient",
            WorkspaceProfile {
                display_placement: "left".into(),
                target_refresh_hz: 60,
                color_mode: "10bit_420".into(),
                preferred_scale: 2,
                preferred_display_target: None,
                updated_at_epoch_sec: 100,
            },
        );

        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let mut platform_raw = MockPlatform::new();
        platform_raw.profile_store = Some(Arc::clone(&store));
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
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "TabletClient".into(),
                width: 2560,
                height: 1600,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        // Drain HelloAck, HostCapabilities, HostDisplaysUpdate, ScreenLockState
        // (restored 10bit_420 on an SDR desktop resolves to Main10 SDR BT.709, not HDR PQ).
        for _ in 0..4 {
            let _ = client.recv_control().await.unwrap();
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();

        // 1. Explicit ClientCapabilities MUST NOT be trapped by restored_profile (60Hz / left):
        //    max_refresh_hz=120 and display_placement="right" must both apply cleanly!
        client
            .send_control(&ControlMessage::ClientCapabilities {
                max_refresh_hz: 120,
                form_factor: "tablet".into(),
                display_placement: "right".into(),
                supports_hevc_10bit: true,
                supports_hevc_444: false,
                supports_client_cursor: false,
                supports_stylus: true,
                supports_client_mic: false,
                color_primaries: None,
                color_transfer: None,
            })
            .await
            .unwrap();
        // Switching color mode back to "auto" from restored "10bit_420" must take effect.
        client
            .send_control(&ControlMessage::VideoQualityControl {
                color_mode: "auto".into(),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged { .. }
        ));
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();
        // Sync RefreshRateControl(120) so VDD updates from 60Hz -> 120Hz once.
        client
            .send_control(&ControlMessage::RefreshRateControl { target_hz: 120 })
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            *platform.placements.lock().unwrap(),
            vec![DisplayPlacement::Right]
        );
        assert_eq!(
            platform
                .video_control
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .target_fps(),
            120
        );
        let restarts_before_resync = platform.video_requests.lock().unwrap().len();
        let placements_before_resync = platform.placements.lock().unwrap().len();
        let vdd_calls_before_resync = platform.vdd_specs.lock().unwrap().len();

        // 2. HelloAck resync storm guard: resending identical VideoQualityControl("auto"),
        //    RefreshRateControl(120), DisplayPlacementControl("right"), and ClientCapabilities
        //    must trigger ZERO redundant capture pipeline restarts, VDD calls, or placement moves!
        client
            .send_control(&ControlMessage::ClientCapabilities {
                max_refresh_hz: 120,
                form_factor: "tablet".into(),
                display_placement: "right".into(),
                supports_hevc_10bit: true,
                supports_hevc_444: false,
                supports_client_cursor: false,
                supports_stylus: true,
                supports_client_mic: false,
                color_primaries: None,
                color_transfer: None,
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::VideoQualityControl {
                color_mode: "auto".into(),
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::RefreshRateControl { target_hz: 120 })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::DisplayPlacementControl {
                placement: "right".into(),
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 77_000 })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::Pong { ts_us: 77_000, .. }
        ));

        assert_eq!(
            platform.video_requests.lock().unwrap().len(),
            restarts_before_resync,
            "unchanged HelloAck resync controls must NOT restart capture pipeline"
        );
        assert_eq!(
            platform.placements.lock().unwrap().len(),
            placements_before_resync,
            "unchanged DisplayPlacementControl must NOT re-invoke set_display_placement"
        );
        assert_eq!(
            platform.vdd_specs.lock().unwrap().len(),
            vdd_calls_before_resync,
            "unchanged RefreshRateControl must NOT re-invoke ensure_virtual_display"
        );

        // 3. Refresh-rate oscillation guard (120Hz -> 60Hz -> 120Hz):
        //    Once VDD is already configured at 120Hz, lowering/raising target FPS within that
        //    ceiling must pace via CaptureControl::set_target_fps() atomically with ZERO VDD
        //    modesets and ZERO capture/NVENC pipeline restarts!
        client
            .send_control(&ControlMessage::RefreshRateControl { target_hz: 60 })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 78_000 })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::Pong { ts_us: 78_000, .. }
        ));
        assert_eq!(
            platform
                .video_control
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .target_fps(),
            60
        );
        assert_eq!(
            platform.vdd_specs.lock().unwrap().len(),
            vdd_calls_before_resync,
            "lowering RefreshRateControl 120->60 must NOT modeset VDD"
        );
        assert_eq!(
            platform.video_requests.lock().unwrap().len(),
            restarts_before_resync,
            "lowering RefreshRateControl 120->60 must NOT restart capture pipeline"
        );

        client
            .send_control(&ControlMessage::RefreshRateControl { target_hz: 120 })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 79_000 })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::Pong { ts_us: 79_000, .. }
        ));
        assert_eq!(
            platform
                .video_control
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .target_fps(),
            120
        );
        assert_eq!(
            platform.vdd_specs.lock().unwrap().len(),
            vdd_calls_before_resync,
            "returning RefreshRateControl 60->120 within existing 120Hz VDD ceiling must NOT modeset VDD"
        );
        assert_eq!(
            platform.video_requests.lock().unwrap().len(),
            restarts_before_resync,
            "returning RefreshRateControl 60->120 within existing 120Hz VDD ceiling must NOT restart capture pipeline"
        );

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn win_l_lock_transition_releases_held_keys_mouse_and_pen_immediately() {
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
                client_name: "LockReleaseClient".into(),
                width: 1920,
                height: 1080,
                scale: 1,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        for _ in 0..4 {
            let _ = client.recv_control().await.unwrap();
        }
        assert_eq!(platform.release_all_keys_count.load(Ordering::SeqCst), 0);

        // Wait deterministically for handle_session to wire the lock monitor before simulating Win+L.
        let lock_tx = {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(tx) = platform.lock_tx.lock().unwrap().clone() {
                    break tx;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for handle_session to start lock monitor"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        lock_tx
            .send(LockStateSnapshot {
                state: crate::lock_screen::DesktopState::Locked,
                locked: true,
                secure_desktop: true,
                desktop_name: "Winlogon".into(),
                service_unlock_available: false,
                suggested_username: String::new(),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::ScreenLockState { locked: true, .. }
        ));
        assert_eq!(
            platform.release_all_keys_count.load(Ordering::SeqCst),
            1,
            "Win+L transition onto lock desktop must invoke release_all_keys immediately"
        );

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        // Disconnect teardown calls release_all_keys again (count == 2).
        assert_eq!(platform.release_all_keys_count.load(Ordering::SeqCst), 2);
        server.close();
    }

    #[tokio::test]
    async fn reconnect_immediately_supersedes_stale_session_without_detaching_vdd() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::new());
        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());
        let control = SessionControlHandle::new();

        let srv_bg = Arc::clone(&server);
        let plat_bg = Arc::clone(&platform);
        let ctrl_bg = control.clone();
        let loop_task = tokio::spawn(async move {
            run_server_loop_with_control(srv_bg, plat_bg, status_tx, ctrl_bg).await;
        });

        // 1. Client 1 connects and completes Hello on virtual display, then stays open (simulating
        //    a half-open/dropped tablet whose QUIC idle timeout would otherwise stall reconnects 20s).
        let (client1, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect client1");
        client1
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "TabS9Ultra-1".into(),
                width: 1848,
                height: 2960,
                scale: 2,
                orientation: Orientation::Portrait,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: Some("tab-s9-ultra".into()),
            })
            .await
            .unwrap();
        assert!(matches!(
            client1.recv_control().await.unwrap(),
            ControlMessage::HelloAck { .. }
        ));
        for _ in 0..3 {
            let _ = client1.recv_control().await.unwrap();
        }

        // 2. Client 2 reconnects immediately WITHOUT client1 sending Disconnect or closing.
        let t0 = Instant::now();
        let (client2, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect client2");
        client2
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "TabS9Ultra-2".into(),
                width: 1848,
                height: 2960,
                scale: 2,
                orientation: Orientation::Portrait,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: Some("tab-s9-ultra".into()),
            })
            .await
            .unwrap();
        let ack2 = tokio::time::timeout(Duration::from_secs(3), client2.recv_control())
            .await
            .expect("client2 HelloAck must not stall behind stale client1")
            .expect("client2 recv HelloAck");
        assert!(matches!(ack2, ControlMessage::HelloAck { .. }));
        assert!(
            t0.elapsed() < Duration::from_secs(3),
            "reconnect handover must supersede stale session immediately"
        );
        for _ in 0..3 {
            let _ = client2.recv_control().await.unwrap();
        }

        // Handover preserved the attached virtual display (no mid-handover detach!).
        assert_eq!(
            platform
                .vdd_restored_without_detach_count
                .load(Ordering::SeqCst),
            1
        );
        assert_eq!(platform.vdd_restored_count.load(Ordering::SeqCst), 0);

        // 3. Clean disconnect of client2 MUST trigger full disconnect restore/auto-detach!
        client2
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while platform.vdd_restored_count.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(platform.vdd_restored_count.load(Ordering::SeqCst), 1);

        client1.close();
        client2.close();
        server.close();
        let _ = tokio::time::timeout(Duration::from_secs(2), loop_task).await;
    }

    #[tokio::test]
    async fn passive_capture_dimension_change_emits_display_changed_automatically() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::new());
        platform.retain_video_tx.store(true, Ordering::SeqCst);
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
                client_name: "PassiveResizeTablet".into(),
                width: 2960,
                height: 1664,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        // Drain HelloAck, HostCapabilities, HostDisplaysUpdate, ScreenLockState.
        for _ in 0..4 {
            let _ = client.recv_control().await.unwrap();
        }
        // Receive initial 2960x1664 landscape frame; must NOT emit a redundant DisplayChanged.
        let initial_media = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("initial media timeout")
            .expect("initial media");
        assert!(matches!(
            initial_media,
            ReceivedMedia::Video { header, .. } if (header.width, header.height) == (2960, 1664)
        ));

        let v_tx = platform
            .retained_video_tx
            .lock()
            .unwrap()
            .clone()
            .expect("retained video_tx");

        // 1. Simulate Windows Display Settings rotation (`2960x1664` -> `1664x2960`):
        //    CapturePipeline recycles DXGI and emits a portrait frame -> video_pump MUST
        //    automatically send `ControlMessage::DisplayChanged` matching `(1664, 2960, Portrait)`.
        v_tx.send(EncodedVideoFrame {
            header: VideoFrameHeader {
                gop_id: 2,
                frame_id: 2,
                pts_us: 16_000,
                width: 1664,
                height: 2960,
                codec: VideoCodec::Hevc,
                flags: VIDEO_FLAG_KEYFRAME,
            },
            payload: Bytes::from_static(b"\x00\x00\x00\x01\x65portrait-idr"),
            encode_us: 2_500,
            acquired_at: None,
        })
        .await
        .unwrap();

        let changed_portrait = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .expect("passive portrait DisplayChanged timeout")
            .expect("passive portrait DisplayChanged");
        assert_eq!(
            changed_portrait,
            ControlMessage::DisplayChanged {
                width: 1664,
                height: 2960,
                scale: 2,
                orientation: Orientation::Portrait,
                color_primaries: Some("bt709".to_string()),
                color_transfer: Some("sdr".to_string()),
            }
        );
        let portrait_media = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("portrait media timeout")
            .expect("portrait media");
        assert!(matches!(
            portrait_media,
            ReceivedMedia::Video { header, .. } if (header.width, header.height) == (1664, 2960)
        ));

        // 2. Subsequent steady-state frame at the same `1664x2960` dimensions MUST NOT emit a
        //    duplicate DisplayChanged (verify via Ping -> Pong).
        v_tx.send(EncodedVideoFrame {
            header: VideoFrameHeader {
                gop_id: 2,
                frame_id: 3,
                pts_us: 32_000,
                width: 1664,
                height: 2960,
                codec: VideoCodec::Hevc,
                flags: 0,
            },
            payload: Bytes::from_static(b"\x00\x00\x00\x01\x01portrait-p"),
            encode_us: 1_200,
            acquired_at: None,
        })
        .await
        .unwrap();
        let portrait_p_media = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("portrait P-frame timeout")
            .expect("portrait P-frame");
        assert!(matches!(
            portrait_p_media,
            ReceivedMedia::Video { header, .. } if (header.width, header.height) == (1664, 2960)
        ));
        client
            .send_control(&ControlMessage::Ping { ts_us: 99_000 })
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::Pong { ts_us: 99_000, .. }
        ));

        // 3. Rotating back to landscape (`1664x2960` -> `2960x1664`) emits Landscape DisplayChanged.
        v_tx.send(EncodedVideoFrame {
            header: VideoFrameHeader {
                gop_id: 3,
                frame_id: 4,
                pts_us: 48_000,
                width: 2960,
                height: 1664,
                codec: VideoCodec::Hevc,
                flags: VIDEO_FLAG_KEYFRAME,
            },
            payload: Bytes::from_static(b"\x00\x00\x00\x01\x65landscape-idr"),
            encode_us: 2_400,
            acquired_at: None,
        })
        .await
        .unwrap();
        let changed_landscape = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .expect("passive landscape DisplayChanged timeout")
            .expect("passive landscape DisplayChanged");
        assert_eq!(
            changed_landscape,
            ControlMessage::DisplayChanged {
                width: 2960,
                height: 1664,
                scale: 2,
                orientation: Orientation::Landscape,
                color_primaries: Some("bt709".to_string()),
                color_transfer: Some("sdr".to_string()),
            }
        );

        drop(v_tx);
        *platform.retained_video_tx.lock().unwrap() = None;
        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
    }

    #[tokio::test]
    async fn gamepad_connect_fast_input_rumble_and_disconnect_all_teardown() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::with_gamepad_driver(true));
        let (status_tx, status_rx) = watch::channel(SessionStatusSnapshot::default());

        let srv_bg = Arc::clone(&server);
        let plat_bg = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            let sess = Arc::new(srv_bg.accept().await.unwrap());
            let _ = handle_session(sess, plat_bg, status_tx).await;
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();

        // 1. Connect slot 0 (Xbox360) and slot 1 (DualShock4)
        client
            .send_control(&ControlMessage::GamepadConnect {
                slot: 0,
                kind: GamepadKind::Xbox360,
                name: "Xbox Wireless".into(),
            })
            .await
            .unwrap();
        let status0 = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .expect("slot 0 status timeout")
            .unwrap();
        assert_eq!(
            status0,
            ControlMessage::GamepadStatus {
                slot: 0,
                connected: true,
                driver_ready: true,
                kind: GamepadKind::Xbox360,
                message: "ViGEmBus ready".into(),
            }
        );

        client
            .send_control(&ControlMessage::GamepadConnect {
                slot: 1,
                kind: GamepadKind::DualShock4,
                name: "DualSense".into(),
            })
            .await
            .unwrap();
        let status1 = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .expect("slot 1 status timeout")
            .unwrap();
        assert_eq!(
            status1,
            ControlMessage::GamepadStatus {
                slot: 1,
                connected: true,
                driver_ready: true,
                kind: GamepadKind::DualShock4,
                message: "ViGEmBus ready".into(),
            }
        );
        assert_eq!(status_rx.borrow().active_gamepads.len(), 2);

        // 2. Send binary FastInputOp::GamepadState packet and verify delivery to GamepadManager
        let state = GamepadState {
            slot: 1,
            buttons: GAMEPAD_BTN_SOUTH | GAMEPAD_BTN_TOUCHPAD,
            lx: -0.5,
            ly: 1.0,
            rx: 0.25,
            ry: -0.75,
            lt: 120,
            rt: 255,
        };
        client
            .send_fast_input(state.to_fast_packet(true))
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while platform.gamepad_backend.applied_states().is_empty() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let applied = platform.gamepad_backend.applied_states();
        assert_eq!(applied.len(), 1);
        assert_eq!(applied[0], state);
        assert!(platform.remote_input_count.load(Ordering::SeqCst) >= 1);

        // 3. Inject synthetic rumble (non-zero + immediate zero stop) -> verify wire delivery
        let t0 = Instant::now();
        assert!(
            platform
                .gamepad_backend
                .inject_rumble(0, 210, 95, t0)
                .is_some()
        );
        let rumble_on = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .expect("rumble on timeout")
            .unwrap();
        assert_eq!(
            rumble_on,
            ControlMessage::GamepadRumble {
                slot: 0,
                large_motor: 210,
                small_motor: 95,
                duration_ms: 300,
            }
        );
        // Zero stop 2ms later must pass through immediately!
        assert!(
            platform
                .gamepad_backend
                .inject_rumble(0, 0, 0, t0 + Duration::from_millis(2))
                .is_some()
        );
        let rumble_off = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .expect("rumble off timeout")
            .unwrap();
        assert_eq!(
            rumble_off,
            ControlMessage::GamepadRumble {
                slot: 0,
                large_motor: 0,
                small_motor: 0,
                duration_ms: 0,
            }
        );

        // 4. Explicit GamepadDisconnect for slot 0 detaches only slot 0
        client
            .send_control(&ControlMessage::GamepadDisconnect { slot: 0 })
            .await
            .unwrap();
        let disc0 = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .expect("slot 0 disconnect status timeout")
            .unwrap();
        assert_eq!(
            disc0,
            ControlMessage::GamepadStatus {
                slot: 0,
                connected: false,
                driver_ready: true,
                kind: GamepadKind::Xbox360,
                message: String::new(),
            }
        );
        assert_eq!(
            platform.gamepad_backend.connected_slots(),
            vec![(1, GamepadKind::DualShock4)]
        );

        // 5. Abrupt session disconnect while slot 1 is still connected MUST call disconnect_all()
        client.close();
        srv_task.await.unwrap();
        assert!(platform.gamepad_backend.connected_slots().is_empty());
        assert!(platform.gamepad_backend.disconnect_all_calls() >= 1);
        assert_eq!(
            platform.gamepad_backend.zeroed_disconnects(),
            vec![(0, GamepadKind::Xbox360), (1, GamepadKind::DualShock4)]
        );
        server.close();
    }

    #[tokio::test]
    async fn gamepad_connect_returns_honest_missing_driver_status_without_panic() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::with_gamepad_driver(false));
        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());

        let srv_bg = Arc::clone(&server);
        let plat_bg = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            let sess = Arc::new(srv_bg.accept().await.unwrap());
            let _ = handle_session(sess, plat_bg, status_tx).await;
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::GamepadConnect {
                slot: 0,
                kind: GamepadKind::Xbox360,
                name: "Pad".into(),
            })
            .await
            .unwrap();
        let status = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .expect("missing driver status timeout")
            .unwrap();
        assert_eq!(
            status,
            ControlMessage::GamepadStatus {
                slot: 0,
                connected: false,
                driver_ready: false,
                kind: GamepadKind::Xbox360,
                message: VIGEMBUS_MISSING_MESSAGE.into(),
            }
        );

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
    }

    #[tokio::test]
    async fn win_l_lock_transition_zeroes_active_gamepads_without_unplugging() {
        use vela_protocol::DesktopStateKind::{Interactive, Locked};

        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::with_gamepad_driver(true));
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
                client_name: "GamepadLockClient".into(),
                width: 1920,
                height: 1080,
                scale: 1,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        for _ in 0..4 {
            let _ = client.recv_control().await.unwrap();
        }

        // Consume the initial IDR now. Control and media travel independently, so an
        // unread pre-lock IDR could otherwise satisfy a wait after ScreenLockState(false).
        let next_video = async || {
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let ReceivedMedia::Video { header, .. } = client.recv_media().await.unwrap()
                    {
                        assert!(header.is_keyframe(), "capture must start with an IDR");
                        break header;
                    }
                }
            })
            .await
            .expect("missing interactive IDR")
        };
        let initial = next_video().await;
        let lock_tx = platform.lock_tx.lock().unwrap().clone().unwrap();

        // 1. Attach slot 0 (Xbox360) and slot 1 (DualShock4) and hold active buttons/sticks.
        client
            .send_control(&ControlMessage::GamepadConnect {
                slot: 0,
                kind: GamepadKind::Xbox360,
                name: "Xbox Wireless".into(),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::GamepadStatus {
                slot: 0,
                connected: true,
                ..
            }
        ));
        client
            .send_control(&ControlMessage::GamepadConnect {
                slot: 1,
                kind: GamepadKind::DualShock4,
                name: "DualSense".into(),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::GamepadStatus {
                slot: 1,
                connected: true,
                ..
            }
        ));

        let held_0 = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH,
            lx: 1.0,
            ly: -0.5,
            rx: 0.0,
            ry: 0.5,
            lt: 200,
            rt: 255,
        };
        let held_1 = GamepadState {
            slot: 1,
            buttons: GAMEPAD_BTN_TOUCHPAD,
            lx: -1.0,
            ly: 1.0,
            rx: 0.25,
            ry: -0.25,
            lt: 100,
            rt: 180,
        };
        client
            .send_fast_input(held_0.to_fast_packet(true))
            .await
            .unwrap();
        client
            .send_fast_input(held_1.to_fast_packet(true))
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while platform.gamepad_backend.applied_states().len() < 2 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(platform.gamepad_backend.applied_states(), [held_0, held_1]);

        // 2. Simulate Win+L transition -> MUST zero both connected gamepads WITHOUT unplugging!
        lock_tx
            .send(LockStateSnapshot {
                state: crate::lock_screen::DesktopState::Locked,
                locked: true,
                secure_desktop: true,
                desktop_name: "Winlogon".into(),
                service_unlock_available: false,
                suggested_username: String::new(),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::ScreenLockState { locked: true, .. }
        ));
        assert_eq!(platform.release_all_keys_count.load(Ordering::SeqCst), 1);

        let neutral_0 = GamepadState::default();
        let neutral_1 = GamepadState {
            slot: 1,
            ..neutral_0
        };
        let mut expected = vec![held_0, held_1, neutral_0, neutral_1];
        let slots = [(0, GamepadKind::Xbox360), (1, GamepadKind::DualShock4)];
        assert_eq!(platform.gamepad_backend.applied_states(), expected);
        assert_eq!(platform.gamepad_backend.connected_slots(), slots);
        assert!(platform.gamepad_backend.zeroed_disconnects().is_empty());

        // 3. Locked input must not reach the backend. The gamepad edges all share
        // the ordered fast-input stream, so check the complete history again after resume.
        client
            .send_fast_input(held_0.to_fast_packet(true))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::ProtocolExtensionCapabilities {
                version: 2,
                supports_desktop_state_v2: true,
                supports_display_geometry_v2: false,
            })
            .await
            .unwrap();
        let wait_for_desktop = async |expected_state, frozen| {
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let ControlMessage::DesktopStateV2 {
                        state,
                        input_frozen,
                        desktop_epoch,
                        ..
                    } = client.recv_control().await.unwrap()
                        && state == expected_state
                        && input_frozen == frozen
                    {
                        break desktop_epoch;
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("missing {expected_state:?} with input_frozen={frozen}"))
        };
        let locked_epoch = wait_for_desktop(Locked, true).await;
        assert_eq!(platform.gamepad_backend.applied_states(), expected);

        // 4. ScreenLockState(false) precedes capture rebuild. Require both the new
        // capture's IDR and input unfreeze for this specific interactive desktop.
        lock_tx.send(LockStateSnapshot::default()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !matches!(
                client.recv_control().await.unwrap(),
                ControlMessage::ScreenLockState { locked: false, .. }
            ) {}
        })
        .await
        .expect("missing unlock notification");
        let interactive_epoch = wait_for_desktop(Interactive, true).await;
        assert!(interactive_epoch > locked_epoch);
        let fresh = next_video().await;
        assert!(fresh.gop_id > initial.gop_id && fresh.frame_id > initial.frame_id);
        assert_eq!(
            wait_for_desktop(Interactive, false).await,
            interactive_epoch
        );

        let resumed = GamepadState {
            slot: 0,
            buttons: GAMEPAD_BTN_SOUTH,
            ..Default::default()
        };
        client
            .send_fast_input(resumed.to_fast_packet(true))
            .await
            .unwrap();
        client
            .send_fast_input(held_1.to_fast_packet(true))
            .await
            .unwrap();
        expected.extend([resumed, held_1]);
        let deadline = Instant::now() + Duration::from_secs(2);
        while platform.gamepad_backend.applied_states().len() < expected.len()
            && Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(platform.gamepad_backend.applied_states(), expected);
        assert_eq!(platform.gamepad_backend.connected_slots(), slots);
        assert!(platform.gamepad_backend.zeroed_disconnects().is_empty());

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
    }

    #[test]
    fn initial_bitrate_kbps_for_ip_tiers_loopback_private_lan_and_wan_cgnat() {
        use std::net::IpAddr;

        // Loopback / USB ADB tunnel -> 45 Mbps
        for addr in ["127.0.0.1", "127.0.1.1", "::1", "::ffff:127.0.0.1"] {
            assert_eq!(
                initial_bitrate_kbps_for_ip(addr.parse::<IpAddr>().unwrap()),
                45_000,
                "expected 45_000 kbps for loopback {addr}"
            );
        }

        // RFC1918 / link-local / IPv6 ULA & link-local private LAN -> 35 Mbps
        for addr in [
            "192.168.1.42",
            "10.0.0.5",
            "172.16.0.1",
            "172.31.255.254",
            "169.254.10.20",
            "fc00::1",
            "fd12:3456:789a::1",
            "fe80::1",
            "::ffff:192.168.50.10",
            "::ffff:10.0.0.9",
        ] {
            assert_eq!(
                initial_bitrate_kbps_for_ip(addr.parse::<IpAddr>().unwrap()),
                35_000,
                "expected 35_000 kbps for private LAN {addr}"
            );
        }

        // Tailscale CGNAT (100.64.0.0/10) and public WAN IPv4/IPv6 -> 20 Mbps
        for addr in [
            "100.64.0.1",
            "100.100.100.100",
            "100.127.255.254",
            "::ffff:100.64.0.12",
            "172.15.0.1",
            "172.32.0.1",
            "8.8.8.8",
            "1.1.1.1",
            "2001:db8::1",
            "240e:390::42",
            "fd7a:115c:a1e0::1",
            "::ffff:8.8.8.8",
        ] {
            assert_eq!(
                initial_bitrate_kbps_for_ip(addr.parse::<IpAddr>().unwrap()),
                20_000,
                "expected 20_000 kbps for WAN/CGNAT {addr}"
            );
        }
    }

    #[tokio::test]
    async fn v08_agent_snapshot_ax_tree_action_and_live_permission_tier_gating() {
        let cert_dir = std::env::temp_dir().join(format!(
            "vela-win-v08-agent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&cert_dir);
        std::fs::create_dir_all(&cert_dir).unwrap();

        let server =
            Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), Some(&cert_dir)).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let token = server.pairing_token();

        let mut platform = MockPlatform::new();
        platform.downloads = cert_dir.join("downloads");
        let platform = Arc::new(platform);
        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());
        let srv_bg = Arc::clone(&server);
        let plat_bg = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            run_server_loop(srv_bg, plat_bg, status_tx).await;
        });

        let client_id = vela_transport::tls::ClientIdentity::generate_ephemeral().unwrap();
        let (client, _, _) = vela_transport::connect_direct_with_identity(
            addr,
            Some(&fp),
            &client_id,
            Duration::from_secs(3),
        )
        .await
        .expect("connect agent");

        // 1. Handshake as an agent and immediately pause video (0-grace capture stop).
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "vela-cli".into(),
                width: 1280,
                height: 720,
                scale: 1,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: Some(token),
                client_id: Some("vela-cli-test".into()),
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::ClientCapabilities {
                max_refresh_hz: 60,
                form_factor: "agent".into(),
                display_placement: "right".into(),
                supports_hevc_10bit: false,
                supports_hevc_444: false,
                supports_client_cursor: false,
                supports_stylus: false,
                supports_client_mic: false,
                color_primaries: None,
                color_transfer: None,
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::VideoStreamControl { paused: true })
            .await
            .unwrap();

        // Drain handshake messages until Ping/Pong proves agent pause processed.
        client
            .send_control(&ControlMessage::Ping { ts_us: 7001 })
            .await
            .unwrap();
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
                .await
                .expect("handshake pong timeout")
                .unwrap();
            if matches!(msg, ControlMessage::Pong { ts_us: 7001, .. }) {
                break;
            }
        }
        // Video capture must be stopped immediately for agent pause.
        if let Some(vc) = platform.video_control.lock().unwrap().as_ref() {
            assert!(
                vc.is_stopped(),
                "agent pause should stop capture immediately"
            );
        }

        // 2. Request on-demand Snapshot + Sparse AX Tree concurrently.
        client
            .send_control(&ControlMessage::SnapshotRequest {
                request_id: 42,
                display_id: None,
                window_id: None,
                max_width: 1280,
                format: StillFormat::Png,
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::AxTreeRequest {
                request_id: 43,
                display_id: None,
                window_id: Some(101),
                max_depth: 5,
                max_nodes: 50,
            })
            .await
            .unwrap();

        let (still_hdr, still_bytes) = loop {
            match tokio::time::timeout(Duration::from_secs(3), client.recv_media())
                .await
                .expect("snapshot still timeout")
                .unwrap()
            {
                ReceivedMedia::Still { header, payload }
                    if header.gop_id == vela_protocol::SNAPSHOT_GOP_ID =>
                {
                    break (header, payload);
                }
                _ => continue,
            }
        };
        assert_eq!(still_hdr.gop_id, vela_protocol::SNAPSHOT_GOP_ID);
        assert_eq!(still_hdr.frame_id, 42);
        assert_eq!(still_hdr.width, 1280);
        assert!(still_bytes.starts_with(b"\x89PNG"));

        let ax_tree = loop {
            let msg = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
                .await
                .expect("AxTreeResponse timeout")
                .unwrap();
            if let ControlMessage::AxTreeResponse {
                request_id: 43,
                elements,
                ..
            } = msg
            {
                break elements;
            }
        };
        assert_eq!(ax_tree.len(), 2);
        assert!(ax_tree[1].is_secure);
        assert!(ax_tree[1].value.is_empty());

        // 3. AxActionRequest succeeds on allowed token, returns STALE_ELEMENT on unknown token.
        client
            .send_control(&ControlMessage::AxActionRequest {
                request_id: 44,
                token: "s00000001:0".into(),
                action: "press".into(),
                text: None,
            })
            .await
            .unwrap();
        let act_ok = loop {
            let msg = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
                .await
                .expect("AxActionResponse timeout")
                .unwrap();
            if let ControlMessage::AxActionResponse {
                request_id: 44, ok, ..
            } = msg
            {
                break ok;
            }
        };
        assert!(act_ok);

        let upload = cert_dir.join("upload.txt");
        std::fs::write(&upload, b"secret").unwrap();
        let offer = |transfer_id| ControlMessage::FileOffer {
            transfer_id,
            filename: "upload.txt".into(),
            size_bytes: 6,
            sha256_hex: sha256_hex_bytes(b"secret"),
        };
        client.send_control(&offer(71)).await.unwrap();
        loop {
            if let ControlMessage::FileResponse {
                transfer_id: 71,
                accepted,
                ..
            } = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
                .await
                .unwrap()
                .unwrap()
            {
                assert!(accepted);
                break;
            }
        }

        // 4. Live-downgrade peer permission tier to ObserveOnly -> AxActionRequest MUST return TIER_DENIED.
        let enrolled_peer_id = format!("tls:{}", client_id.fingerprint_hex());
        // A stream that already reached staging must still be denied at final commit.
        let staged_offers = PendingFileOfferRegistry::for_host_peer(
            Some(server.auth().clone()),
            Some(&enrolled_peer_id),
        );
        let part = cert_dir.join("staged.part");
        std::fs::write(&part, b"secret").unwrap();
        let digest = sha256_hex_bytes(b"secret");
        assert!(staged_offers.register(
            73,
            PendingFileOffer {
                filename: "revoked.txt".into(),
                size_bytes: 6,
                expected_sha256: digest.clone()
            }
        ));
        assert!(staged_offers.is_authorized(73, 6));
        server
            .auth()
            .set_permission_tier(
                &enrolled_peer_id,
                vela_transport::ClientPermissionTier::ObserveOnly,
            )
            .unwrap();

        client
            .send_control(&ControlMessage::AxActionRequest {
                request_id: 45,
                token: "s00000001:0".into(),
                action: "press".into(),
                text: None,
            })
            .await
            .unwrap();
        let denied_code = loop {
            let msg = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
                .await
                .expect("AgentError timeout")
                .unwrap();
            if let ControlMessage::AgentError {
                request_id: 45,
                code,
                ..
            } = msg
            {
                break code;
            }
        };
        assert_eq!(denied_code, "TIER_DENIED");

        assert!(
            client.send_file_stream(71, &upload).await.is_err(),
            "downgrade must revoke pending offers"
        );
        let receipt = file_transfer::finalize_received_file_progress(
            73,
            &part,
            6,
            &digest,
            &cert_dir,
            &staged_offers,
        );
        assert!(
            matches!(receipt, ControlMessage::FileProgress { transfer_id:73, done: true, ref error, .. } if !error.is_empty())
        );
        assert!(!part.exists() && !cert_dir.join("revoked.txt").exists());
        client.send_control(&offer(72)).await.unwrap();
        loop {
            match tokio::time::timeout(Duration::from_secs(3), client.recv_control())
                .await
                .unwrap()
                .unwrap()
            {
                ControlMessage::FileResponse {
                    transfer_id: 72,
                    accepted: false,
                    reason,
                } => {
                    assert!(!reason.is_empty());
                    break;
                }
                ControlMessage::AgentError { request_id: 0, .. } => {
                    panic!("file refusal requires transfer ID")
                }
                _ => {}
            }
        }
        assert!(!cert_dir.join("downloads/upload.txt").exists());

        // SnapshotRequest remains allowed under ObserveOnly.
        client
            .send_control(&ControlMessage::SnapshotRequest {
                request_id: 46,
                display_id: None,
                window_id: None,
                max_width: 640,
                format: StillFormat::Png,
            })
            .await
            .unwrap();
        let still_hdr2 = loop {
            match tokio::time::timeout(Duration::from_secs(3), client.recv_media())
                .await
                .expect("observe_only snapshot timeout")
                .unwrap()
            {
                ReceivedMedia::Still { header, .. }
                    if header.gop_id == vela_protocol::SNAPSHOT_GOP_ID && header.frame_id == 46 =>
                {
                    break header;
                }
                _ => continue,
            }
        };
        assert_eq!(still_hdr2.frame_id, 46);
        assert_eq!(still_hdr2.width, 640);

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        server.close();
        let _ = tokio::time::timeout(Duration::from_secs(3), srv_task).await;
        let _ = std::fs::remove_dir_all(&cert_dir);
    }

    #[test]
    fn unified_rate_controller_prevents_stream_samples_from_clobbering_vela_rtc() {
        let mut ctrl = vela_transport::UnifiedRateController::new(20_000, 50_000, 120);
        let t0 = Instant::now();
        ctrl.seed_rate(14_500, 60, t0);
        let rtc_act = ctrl.on_stream_sample(
            VideoTransportMode::VelaRtc,
            t0 + Duration::from_millis(250),
            TransportStatsSample {
                rtt: Duration::from_millis(250),
                lost_packets_delta: 40,
                sent_packets_delta: 100,
                congestion_events_delta: 8,
                cwnd_bytes: 4 * 1024,
                actual_send_kbps: Some(500),
            },
            true,
        );
        assert_eq!(rtc_act.target_bitrate_kbps, 14_500);
        assert_eq!(rtc_act.target_fps, 60);
    }

    #[tokio::test]
    async fn rtc_media_capabilities_client_initiated_handshake_and_legacy_non_interference() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::new());
        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());
        let (sess_tx, sess_rx) = tokio::sync::oneshot::channel::<Arc<VelaSession>>();

        let server_ref = Arc::clone(&server);
        let plat_ref = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            let sess = Arc::new(server_ref.accept().await.expect("accept"));
            let _ = sess_tx.send(Arc::clone(&sess));
            handle_session(sess, plat_ref, status_tx).await.unwrap();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect");

        // 1. Legacy client sends Hello only: exact 4-message greeting order, ZERO unsolicited RtcMediaCapabilities.
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "LegacyAndroid".into(),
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

        let host_sess = tokio::time::timeout(Duration::from_secs(3), sess_rx)
            .await
            .expect("host session timeout")
            .expect("host session");

        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(3), client.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::HelloAck { .. }
        ));
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(3), client.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::HostCapabilities { .. }
        ));
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(3), client.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::HostDisplaysUpdate { .. }
        ));
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(3), client.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::ScreenLockState { .. }
        ));

        client
            .send_control(&ControlMessage::Ping { ts_us: 777 })
            .await
            .unwrap();
        let legacy_next = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
            .await
            .expect("pong timeout")
            .expect("pong");
        assert!(
            matches!(legacy_next, ControlMessage::Pong { ts_us: 777, .. }),
            "legacy client must receive Pong directly with zero unsolicited RtcMediaCapabilities; got {legacy_next:?}"
        );
        assert_eq!(
            host_sess.video_transport_mode(),
            VideoTransportMode::StreamPerFrame
        );

        // 2. Client-initiated RtcMediaCapabilities triggers single host ack + ABR cap sync.
        let local_caps = VelaSession::local_rtc_capabilities();
        client.send_control(&local_caps).await.unwrap();
        let host_rtc_ack = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
            .await
            .expect("host RtcMediaCapabilities ack timeout")
            .expect("host RtcMediaCapabilities ack");
        assert_eq!(host_rtc_ack, local_caps);

        // 3. RefreshRateControl updates sync directly into VelaSession's RTC GCC target caps.
        client
            .send_control(&ControlMessage::RefreshRateControl { target_hz: 120 })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 888 })
            .await
            .unwrap();
        let pong_120 = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
            .await
            .expect("pong 120 timeout")
            .expect("pong 120");
        assert!(matches!(pong_120, ControlMessage::Pong { ts_us: 888, .. }));
        assert_eq!(host_sess.rtc_sender_telemetry().target_fps, 120);

        client
            .send_control(&ControlMessage::RefreshRateControl { target_hz: 30 })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 889 })
            .await
            .unwrap();
        let pong_30 = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
            .await
            .expect("pong 30 timeout")
            .expect("pong 30");
        assert!(matches!(pong_30, ControlMessage::Pong { ts_us: 889, .. }));
        assert_eq!(host_sess.rtc_sender_telemetry().target_fps, 30);

        // 4. Subsequent RtcMediaCapabilities from client updates peer caps without duplicating host ack.
        client
            .send_control(&ControlMessage::RtcMediaCapabilities {
                version: 1,
                max_datagram_bytes: 1080,
                fec_schemes: 3,
                adaptive_enabled: false,
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 890 })
            .await
            .unwrap();
        let after_second_caps = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
            .await
            .expect("pong 890 timeout")
            .expect("pong 890");
        assert!(
            matches!(after_second_caps, ControlMessage::Pong { ts_us: 890, .. }),
            "second client RtcMediaCapabilities must not emit duplicate host ack; got {after_second_caps:?}"
        );

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        server.close();
        let _ = tokio::time::timeout(Duration::from_secs(3), srv_task).await;
    }

    #[tokio::test]
    async fn windows_host_pushes_host_direct_endpoints_only_after_rtc_capability_negotiation() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::new());
        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());

        let provider: DirectEndpointsProvider = Arc::new(|port| {
            Some(ControlMessage::HostDirectEndpoints {
                lan_ipv4: "192.168.1.42".into(),
                tailscale_ip: "100.88.1.2".into(),
                global_ipv6s: vec!["240e:390::42".into()],
                port,
            })
        });

        let server_ref = Arc::clone(&server);
        let plat_ref = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            let sess = Arc::new(server_ref.accept().await.expect("accept"));
            handle_session_with_endpoints(
                sess,
                plat_ref,
                status_tx,
                WARM_PAUSE_GRACE_DURATION,
                Arc::new(AtomicBool::new(false)),
                false,
                None,
                addr.port(),
                Some(provider),
            )
            .await
            .unwrap();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect");
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Vela-IPv6-Client".into(),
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

        // Drain 4-message greeting: legacy client receives ZERO unsolicited HostDirectEndpoints.
        for _ in 0..4 {
            let msg = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
                .await
                .unwrap()
                .unwrap();
            assert!(!matches!(msg, ControlMessage::HostDirectEndpoints { .. }));
        }
        client
            .send_control(&ControlMessage::Ping { ts_us: 101 })
            .await
            .unwrap();
        let pong = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(pong, ControlMessage::Pong { ts_us: 101, .. }),
            "legacy client before RTC negotiation must not receive HostDirectEndpoints; got {pong:?}"
        );

        // Now advertise 0x09 RtcCapabilities -> host replies on 0x09 AND pushes HostDirectEndpoints!
        let local_hdr = VelaSession::local_rtc_capabilities_header();
        client
            .send_rtc_capabilities_stream(local_hdr)
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(3), client.recv_rtc_capabilities())
            .await
            .expect("host 0x09 reply timeout")
            .expect("host 0x09 reply");

        let pushed = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
            .await
            .expect("HostDirectEndpoints timeout")
            .expect("HostDirectEndpoints");
        assert_eq!(
            pushed,
            ControlMessage::HostDirectEndpoints {
                lan_ipv4: "192.168.1.42".into(),
                tailscale_ip: "100.88.1.2".into(),
                global_ipv6s: vec!["240e:390::42".into()],
                port: addr.port(),
            }
        );

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        server.close();
        let _ = tokio::time::timeout(Duration::from_secs(3), srv_task).await;
    }

    #[tokio::test]
    async fn windows_host_negotiates_rtc_capabilities_over_0x09_without_stream0_59() {
        use vela_protocol::VIDEO_FLAG_KEYFRAME;
        use vela_transport::rtc::{RtcRoutingPolicy, VideoTransportMode};

        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::new());
        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());
        let (sess_tx, sess_rx) = tokio::sync::oneshot::channel();

        let server_ref = Arc::clone(&server);
        let plat_ref = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            let sess = Arc::new(server_ref.accept().await.expect("accept"));
            let _ = sess_tx.send(Arc::clone(&sess));
            handle_session(sess, plat_ref, status_tx).await.unwrap();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect");
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Vela-v0.8-0x09".into(),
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

        let host_sess = tokio::time::timeout(Duration::from_secs(3), sess_rx)
            .await
            .expect("host session timeout")
            .expect("host session");

        // Drain 4-message greeting
        for _ in 0..4 {
            let _ = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
                .await
                .unwrap()
                .unwrap();
        }

        // Client advertises via 0x09 uni-stream (zero Stream-0 discriminant 59).
        let local_hdr = VelaSession::local_rtc_capabilities_header();
        client
            .send_rtc_capabilities_stream(local_hdr)
            .await
            .unwrap();
        let host_reply =
            tokio::time::timeout(Duration::from_secs(3), client.recv_rtc_capabilities())
                .await
                .expect("host 0x09 reply timeout")
                .expect("host 0x09 reply");
        assert_eq!(host_reply, local_hdr);

        // Stream 0 MUST receive Pong directly with ZERO Stream-0 RtcMediaCapabilities (59).
        client
            .send_control(&ControlMessage::Ping { ts_us: 9090 })
            .await
            .unwrap();
        let next = tokio::time::timeout(Duration::from_secs(3), client.recv_control())
            .await
            .expect("pong timeout")
            .expect("pong");
        assert!(
            matches!(next, ControlMessage::Pong { ts_us: 9090, .. }),
            "0x09 negotiation must emit zero Stream-0 discriminant 59; got {next:?}"
        );

        host_sess.set_rtc_routing_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);
        let hdr = VideoFrameHeader {
            gop_id: 1,
            frame_id: 1,
            pts_us: 16_667,
            width: 1280,
            height: 720,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let _ = host_sess
            .send_video_frame(hdr, Bytes::from_static(&[0, 0, 0, 1, 0x26]))
            .await
            .unwrap();
        assert_eq!(
            host_sess.video_transport_mode(),
            VideoTransportMode::VelaRtc,
            "Windows host must activate VelaRtc via 0x09 uni-stream"
        );

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        server.close();
        let _ = tokio::time::timeout(Duration::from_secs(3), srv_task).await;
    }

    #[tokio::test]
    async fn display_switch_drops_pre_idr_pframe_advances_gop_and_handles_capture_fallback_without_disconnect()
     {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::new());
        platform
            .emit_pre_idr_pframe_after_restart
            .store(true, Ordering::SeqCst);
        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());

        let srv_ref = Arc::clone(&server);
        let plat_ref = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            let sess = Arc::new(srv_ref.accept().await.expect("accept"));
            handle_session(sess, plat_ref, status_tx).await.unwrap();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect");

        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "SwitchResilienceTab".into(),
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
        for _ in 0..4 {
            let _ = client.recv_control().await.unwrap();
        }
        let first_media = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("initial media timeout")
            .expect("initial media");
        let first_gop = match first_media {
            ReceivedMedia::Video { header, .. } => {
                assert!(header.is_keyframe());
                header.gop_id
            }
            other => panic!("expected initial video IDR, got {other:?}"),
        };

        // Negotiate vela-rtc capabilities so display switch also exercises RTC-enabled sessions.
        client
            .send_control(&ControlMessage::RtcMediaCapabilities {
                version: 1,
                max_datagram_bytes: 1080,
                fec_schemes: 3,
                adaptive_enabled: true,
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::RtcMediaCapabilities { .. }
        ));

        // 1. Switch `virtual -> primary`: MockPlatform injects a stray P-frame before the IDR;
        //    `video_pump` MUST drop that stray P-frame and deliver a fresh IDR with `gop_id > first_gop`!
        client
            .send_control(&ControlMessage::DisplayTargetControl {
                target: "primary".into(),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged {
                width: 2560,
                height: 1440,
                ..
            }
        ));
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::HostDisplaysUpdate {
                ref active_display_id,
                ..
            } if active_display_id == "primary"
        ));
        let post_switch_media = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("post-switch IDR timeout")
            .expect("post-switch IDR");
        let switched_gop = match post_switch_media {
            ReceivedMedia::Video { header, .. } => {
                assert!(
                    header.is_keyframe(),
                    "first video frame after display switch MUST be an IDR keyframe (stray P-frame must be dropped)"
                );
                assert!(
                    header.gop_id > first_gop,
                    "post-switch IDR gop_id ({}) must advance strictly above pre-switch gop_id ({})",
                    header.gop_id,
                    first_gop
                );
                assert_eq!((header.width, header.height), (2560, 1440));
                header.gop_id
            }
            other => panic!("expected post-switch video IDR, got {other:?}"),
        };

        // Explicitly selecting the same monitor still tears down the old capture. The
        // real session must deliver another fresh IDR even though its geometry is unchanged.
        let previous = platform.video_control.lock().unwrap().clone().unwrap();
        let starts = platform.video_requests.lock().unwrap().len();
        client
            .send_control(&ControlMessage::DisplayTargetControl {
                target: "primary".into(),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged {
                width: 2560,
                height: 1440,
                ..
            }
        ));
        assert!(
            matches!(client.recv_control().await.unwrap(), ControlMessage::HostDisplaysUpdate { active_display_id, .. } if active_display_id == "primary")
        );
        let repeated = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("same-target IDR")
            .unwrap();
        assert!(
            matches!(repeated, ReceivedMedia::Video {header, ..} if header.is_keyframe() && header.gop_id > switched_gop)
        );
        assert!(previous.is_stopped());
        assert_eq!(platform.video_requests.lock().unwrap().len(), starts + 1);

        // 2. Switch back to `virtual`, then simulate capture discovering a renumbered VDD
        //    (`\\.\DISPLAY3`) followed by total VDD disappearance falling back to `\\.\DISPLAY1`:
        //    session MUST stay connected and emit honest DisplayChanged + HostDisplaysUpdate!
        client
            .send_control(&ControlMessage::DisplayTargetControl {
                target: "virtual".into(),
            })
            .await
            .unwrap();
        let _ = client.recv_control().await.unwrap(); // DisplayChanged
        let _ = client.recv_control().await.unwrap(); // HostDisplaysUpdate
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();

        let target_tx = platform
            .retained_target_event_tx
            .lock()
            .unwrap()
            .clone()
            .expect("retained target_event_tx");
        target_tx
            .send(CaptureTargetEvent::ReboundVirtual {
                device_name: r"\\.\DISPLAY3".into(),
                width: 1920,
                height: 1080,
            })
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::HostDisplaysUpdate {
                ref active_display_id,
                ..
            } if active_display_id == "virtual"
        ));
        assert_eq!(
            platform.bound_target_device.lock().unwrap().as_deref(),
            Some(r"\\.\DISPLAY3")
        );

        target_tx
            .send(CaptureTargetEvent::FallbackPhysical {
                device_name: Some(r"\\.\DISPLAY1".into()),
                width: 2560,
                height: 1440,
                reason: "VDD disappeared mid-session".into(),
            })
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::DisplayChanged {
                width: 2560,
                height: 1440,
                ..
            }
        ));
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::HostDisplaysUpdate {
                ref active_display_id,
                ..
            } if active_display_id == "primary"
        ));
        assert_eq!(
            platform.bound_target_device.lock().unwrap().as_deref(),
            Some(r"\\.\DISPLAY1")
        );
        assert!(!platform.bound_target_is_virtual.load(Ordering::SeqCst));

        // QUIC session remained completely healthy throughout all switches and fallback!
        client
            .send_control(&ControlMessage::Ping { ts_us: 999_001 })
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::Pong { ts_us: 999_001, .. }
        ));

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        server.close();
        let _ = tokio::time::timeout(Duration::from_secs(3), srv_task).await;
    }

    #[tokio::test]
    async fn reconnect_arriving_during_disconnect_evacuation_skips_vdd_detach_for_warm_handover() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::new());
        let (evac_started_tx, evac_started_rx) = std::sync::mpsc::channel();
        let (evac_release_tx, evac_release_rx) = std::sync::mpsc::channel();
        *platform.evacuate_started_tx.lock().unwrap() = Some(evac_started_tx);
        *platform.evacuate_release_rx.lock().unwrap() = Some(evac_release_rx);

        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());
        let control = SessionControlHandle::new();

        let srv_bg = Arc::clone(&server);
        let plat_bg = Arc::clone(&platform);
        let ctrl_bg = control.clone();
        let loop_task = tokio::spawn(async move {
            run_server_loop_with_control(srv_bg, plat_bg, status_tx, ctrl_bg).await;
        });

        // 1. Client 1 connects on virtual display, then sends Disconnect to enter teardown evacuation.
        let (client1, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect client1");
        client1
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "RaceClient-1".into(),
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
        for _ in 0..4 {
            let _ = client1.recv_control().await.unwrap();
        }

        client1
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();

        // Wait deterministically until Client 1 is inside `evacuate_virtual_display_windows()`.
        tokio::task::spawn_blocking(move || {
            evac_started_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("client1 entered evacuation")
        })
        .await
        .unwrap();

        // 2. Client 2 connects and sends Hello WHILE Client 1's disconnect teardown is mid-evacuation!
        //    Sending Hello opens bidi control stream-0 so `server.accept()` completes immediately
        //    and sets `superseded = true` before evacuation finishes.
        let (client2, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect client2 during evacuation");
        client2
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "RaceClient-2".into(),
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
        // Allow `run_server_loop_with_control`'s `server.accept()` branch to set `superseded = true`.
        tokio::time::sleep(Duration::from_millis(60)).await;
        let _ = evac_release_tx.send(());
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(3), client2.recv_control())
                .await
                .expect("client2 HelloAck timeout")
                .expect("client2 HelloAck"),
            ControlMessage::HelloAck { .. }
        ));

        // Client 1's teardown re-checked `superseded_by_next` right before detaching and chose
        // warm `restore_virtual_display_without_detach` (count=1) instead of detaching (count=0)!
        assert_eq!(
            platform
                .vdd_restored_without_detach_count
                .load(Ordering::SeqCst),
            1
        );
        assert_eq!(platform.vdd_restored_count.load(Ordering::SeqCst), 0);

        client2
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while platform.vdd_restored_count.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(platform.vdd_restored_count.load(Ordering::SeqCst), 1);

        client1.close();
        client2.close();
        server.close();
        let _ = tokio::time::timeout(Duration::from_secs(2), loop_task).await;
    }

    #[tokio::test]
    async fn desktop_coordinator_isolates_all_bypasses_and_waits_for_real_keyframe_after_secure_prompt()
     {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::new());
        platform.retain_video_tx.store(true, Ordering::SeqCst);
        platform
            .suppress_initial_idr_after_restart
            .store(true, Ordering::SeqCst);
        platform
            .emit_keyframes_on_resume
            .store(false, Ordering::SeqCst);
        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());

        let plat_srv = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            let conn = Arc::new(server.accept().await.unwrap());
            handle_session(conn, plat_srv, status_tx).await
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "SecureDesk-Test".into(),
                width: 1920,
                height: 1080,
                scale: 1,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        for _ in 0..4 {
            let _ = client.recv_control().await.unwrap();
        }

        // Wait for lock monitor channel to be installed.
        let lock_tx = {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(tx) = platform.lock_tx.lock().unwrap().clone() {
                    break tx;
                }
                assert!(Instant::now() < deadline, "lock_tx not installed");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };

        // Baseline interactive input works.
        client
            .send_control(&ControlMessage::Input(InputEvent::Key {
                mac_keycode: 0,
                modifiers: 0,
                down: true,
            }))
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while platform.inputs.lock().unwrap().is_empty() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(platform.inputs.lock().unwrap().len(), 1);

        // Transition Interactive -> SecurePrompt (UAC).
        lock_tx
            .send(LockStateSnapshot {
                locked: true,
                secure_desktop: true,
                desktop_name: "Winlogon".into(),
                service_unlock_available: false,
                suggested_username: String::new(),
                state: crate::lock_screen::DesktopState::SecurePrompt,
            })
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while platform.release_all_keys_count.load(Ordering::SeqCst) == 0
            && Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(platform.release_all_keys_count.load(Ordering::SeqCst) >= 1);

        // All input & visual bypasses MUST be blocked while isolated in SecurePrompt!
        client
            .send_control(&ControlMessage::Input(InputEvent::Key {
                mac_keycode: 1,
                modifiers: 0,
                down: true,
            }))
            .await
            .unwrap();
        let fast_ptr = FastInputPacket {
            op: FastInputOp::PointerMove as u8,
            flags: 0,
            aux: 0,
            f0: 0.5,
            f1: 0.5,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        client.send_fast_input(fast_ptr).await.unwrap();
        client
            .send_control(&ControlMessage::SwitchSpace { direction: 1 })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::PinchZoom {
                scale_delta: 0.2,
                x_norm: 0.5,
                y_norm: 0.5,
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::WindowThumbnailsRequest {
                max_width: 320,
                max_height: 180,
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::DisplayThumbnailsRequest {
                max_width: 320,
                max_height: 180,
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::SnapshotRequest {
                request_id: 77,
                display_id: None,
                window_id: None,
                max_width: 640,
                format: StillFormat::Png,
            })
            .await
            .unwrap();

        // Expect AgentError { code: "DESKTOP_ISOLATED" } and zero bypass side effects.
        let mut saw_isolated_snap_err = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(Ok(msg)) =
                tokio::time::timeout(Duration::from_millis(200), client.recv_control()).await
                && matches!(
                    msg,
                    ControlMessage::AgentError {
                        request_id: 77,
                        ref code,
                        ..
                    } if code == "DESKTOP_ISOLATED"
                )
            {
                saw_isolated_snap_err = true;
                break;
            }
        }
        assert!(
            saw_isolated_snap_err,
            "snapshot must fail closed with DESKTOP_ISOLATED"
        );
        assert_eq!(platform.inputs.lock().unwrap().len(), 1);
        assert!(platform.fast_inputs.lock().unwrap().is_empty());
        assert!(platform.spaces.lock().unwrap().is_empty());
        assert!(platform.zooms.lock().unwrap().is_empty());
        assert_eq!(platform.window_thumb_calls.load(Ordering::SeqCst), 0);
        assert_eq!(platform.display_thumb_calls.load(Ordering::SeqCst), 0);

        // Return SecurePrompt -> Interactive: capture rebuilds, but input MUST remain frozen
        // until a real IDR keyframe of the new epoch is delivered (P-frame alone MUST NOT unlock).
        let video_restarts_before = platform.video_requests.lock().unwrap().len();
        lock_tx
            .send(LockStateSnapshot {
                locked: false,
                secure_desktop: false,
                desktop_name: "Default".into(),
                service_unlock_available: false,
                suggested_username: String::new(),
                state: crate::lock_screen::DesktopState::Interactive,
            })
            .await
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        while platform.video_requests.lock().unwrap().len() <= video_restarts_before
            && Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(platform.video_requests.lock().unwrap().len() > video_restarts_before);

        // Feed a P-frame (non-keyframe) first: input MUST stay frozen!
        let vtx = platform
            .retained_video_tx
            .lock()
            .unwrap()
            .clone()
            .expect("retained video tx");
        vtx.send(EncodedVideoFrame {
            header: VideoFrameHeader {
                gop_id: 2,
                frame_id: 2,
                pts_us: 2_000,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: 0,
            },
            payload: Bytes::from_static(&[0, 0, 0, 1]),
            encode_us: 1_000,
            acquired_at: None,
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        client
            .send_control(&ControlMessage::Input(InputEvent::Key {
                mac_keycode: 2,
                modifiers: 0,
                down: true,
            }))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            platform.inputs.lock().unwrap().len(),
            1,
            "P-frame must NOT unfreeze interactive input before real keyframe"
        );

        // Now deliver a real IDR keyframe: input MUST unfreeze and reach platform!
        vtx.send(EncodedVideoFrame {
            header: VideoFrameHeader {
                gop_id: 3,
                frame_id: 3,
                pts_us: 3_000,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: VIDEO_FLAG_KEYFRAME,
            },
            payload: Bytes::from_static(&[0, 0, 0, 1]),
            encode_us: 1_000,
            acquired_at: None,
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        client
            .send_control(&ControlMessage::Input(InputEvent::Key {
                mac_keycode: 3,
                modifiers: 0,
                down: true,
            }))
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while platform.inputs.lock().unwrap().len() < 2 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(platform.inputs.lock().unwrap().len(), 2);

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
    }

    #[tokio::test]
    async fn protocol_extension_capabilities_negotiation_keeps_legacy_peers_silent_and_enables_v2_messages()
     {
        // Case 1: Legacy client (does NOT send ProtocolExtensionCapabilities) never sees 61/62/63.
        {
            let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
            let addr = server.local_addr().unwrap();
            let fp = server.fingerprint_hex();
            let platform = Arc::new(MockPlatform::new());
            let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());
            let plat_srv = Arc::clone(&platform);
            let srv_task = tokio::spawn(async move {
                let conn = Arc::new(server.accept().await.unwrap());
                handle_session(conn, plat_srv, status_tx).await
            });
            let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                .await
                .unwrap();
            client
                .send_control(&ControlMessage::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    client_name: "LegacyClient".into(),
                    width: 1920,
                    height: 1080,
                    scale: 1,
                    orientation: Orientation::Landscape,
                    prefer_codec: VideoCodec::Hevc,
                    pairing_token: None,
                    client_id: None,
                })
                .await
                .unwrap();
            for _ in 0..4 {
                let msg = client.recv_control().await.unwrap();
                assert!(!matches!(
                    msg,
                    ControlMessage::DesktopStateV2 { .. }
                        | ControlMessage::DisplayGeometryV2 { .. }
                        | ControlMessage::ProtocolExtensionCapabilities { .. }
                ));
            }
            let lock_tx = loop {
                if let Some(tx) = platform.lock_tx.lock().unwrap().clone() {
                    break tx;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            lock_tx
                .send(LockStateSnapshot {
                    locked: false,
                    secure_desktop: false,
                    desktop_name: "Unknown".into(),
                    service_unlock_available: false,
                    suggested_username: String::new(),
                    state: crate::lock_screen::DesktopState::AccessDenied,
                })
                .await
                .unwrap();
            client
                .send_control(&ControlMessage::Ping { ts_us: 1234 })
                .await
                .unwrap();
            loop {
                let msg = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                    .await
                    .unwrap()
                    .unwrap();
                assert!(
                    !matches!(
                        msg,
                        ControlMessage::DesktopStateV2 { .. }
                            | ControlMessage::DisplayGeometryV2 { .. }
                            | ControlMessage::ProtocolExtensionCapabilities { .. }
                    ),
                    "legacy client must never receive negotiated v0.9 trailing variants: {msg:?}"
                );
                if matches!(msg, ControlMessage::Pong { ts_us: 1234, .. }) {
                    break;
                }
            }
            client
                .send_control(&ControlMessage::Disconnect)
                .await
                .unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
        }

        // Case 2: Negotiated client receives ProtocolExtensionCapabilities ack + DesktopStateV2 + DisplayGeometryV2.
        {
            let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
            let addr = server.local_addr().unwrap();
            let fp = server.fingerprint_hex();
            let platform = Arc::new(MockPlatform::new());
            let geo = Arc::new(SharedDisplayGeometry::new());
            let mons = platform.monitors.lock().unwrap().clone();
            let snaps = crate::display::build_display_geometry_snapshots(&mons, 1, None);
            let _ = geo.bind_and_refresh(snaps, None, None);
            *platform.shared_geometry.lock().unwrap() = Some(geo);

            let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());
            let plat_srv = Arc::clone(&platform);
            let srv_task = tokio::spawn(async move {
                let conn = Arc::new(server.accept().await.unwrap());
                handle_session(conn, plat_srv, status_tx).await
            });
            let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                .await
                .unwrap();
            client
                .send_control(&ControlMessage::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    client_name: "NegotiatedClient".into(),
                    width: 1920,
                    height: 1080,
                    scale: 1,
                    orientation: Orientation::Landscape,
                    prefer_codec: VideoCodec::Hevc,
                    pairing_token: None,
                    client_id: None,
                })
                .await
                .unwrap();
            for _ in 0..4 {
                let _ = client.recv_control().await.unwrap();
            }

            client
                .send_control(&ControlMessage::ProtocolExtensionCapabilities {
                    version: 1,
                    supports_desktop_state_v2: true,
                    supports_display_geometry_v2: true,
                })
                .await
                .unwrap();

            let mut saw_cap = false;
            let mut saw_desk = false;
            let mut saw_geo = false;
            let deadline = Instant::now() + Duration::from_secs(2);
            while !(saw_cap && saw_desk && saw_geo) && Instant::now() < deadline {
                let msg = tokio::time::timeout(Duration::from_millis(500), client.recv_control())
                    .await
                    .unwrap()
                    .unwrap();
                match msg {
                    ControlMessage::ProtocolExtensionCapabilities {
                        supports_desktop_state_v2: true,
                        supports_display_geometry_v2: true,
                        ..
                    } => saw_cap = true,
                    ControlMessage::DesktopStateV2 {
                        state: vela_protocol::DesktopStateKind::Interactive,
                        ..
                    } => saw_desk = true,
                    ControlMessage::DisplayGeometryV2 { displays, .. } if !displays.is_empty() => {
                        saw_geo = true;
                    }
                    _ => {}
                }
            }
            assert!(saw_cap && saw_desk && saw_geo);

            client
                .send_control(&ControlMessage::Disconnect)
                .await
                .unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
        }
    }

    #[tokio::test]
    async fn missing_bound_display_target_stops_input_without_primary_fallback() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::new());
        let geo = Arc::new(SharedDisplayGeometry::new());
        let mons = platform.monitors.lock().unwrap().clone();
        let snaps = crate::display::build_display_geometry_snapshots(&mons, 1, None);
        // Bind to a vanished display (`\\.\DISPLAY9`): must mark `target_missing = true`!
        let _ = geo.bind_and_refresh(snaps, None, Some(r"\\.\DISPLAY9"));
        assert!(geo.is_target_missing());
        *platform.shared_geometry.lock().unwrap() = Some(geo);

        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());
        let plat_srv = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            let conn = Arc::new(server.accept().await.unwrap());
            handle_session(conn, plat_srv, status_tx).await
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "MissingDisplayClient".into(),
                width: 1920,
                height: 1080,
                scale: 1,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        for _ in 0..4 {
            let _ = client.recv_control().await.unwrap();
        }

        client
            .send_control(&ControlMessage::Input(InputEvent::PointerMove {
                x_norm: 0.5,
                y_norm: 0.5,
            }))
            .await
            .unwrap();
        client
            .send_fast_input(FastInputPacket {
                op: FastInputOp::PointerMove as u8,
                flags: 0,
                aux: 0,
                f0: 0.5,
                f1: 0.5,
                f2: 0.0,
                f3: 0.0,
                f4: 0.0,
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 4242 })
            .await
            .unwrap();
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                .await
                .unwrap()
                .unwrap();
            if matches!(msg, ControlMessage::Pong { ts_us: 4242, .. }) {
                break;
            }
        }
        assert!(
            platform.inputs.lock().unwrap().is_empty(),
            "input MUST halt when bound target display disappears"
        );
        assert!(
            platform.fast_inputs.lock().unwrap().is_empty(),
            "fast input MUST halt when bound target display disappears"
        );

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
    }

    #[test]
    fn resolution_ladder_congestion_requires_real_loss_or_overusing_not_mere_high_rtt() {
        use vela_transport::rtc::BandwidthUsage;
        // Elevated WAN RTT / low bitrate with <3% loss and Normal delay gradient must NOT trigger
        // MFT resolution downscale restarts.
        assert!(!is_resolution_ladder_congested(
            false,
            Some(0),
            0,
            BandwidthUsage::Normal
        ));
        assert!(!is_resolution_ladder_congested(
            false,
            Some(25), // 2.5% < 3%
            2,
            BandwidthUsage::Normal
        ));
        // Real >= 3% packet loss or GCC Overusing triggers resolution congestion cleanly.
        assert!(is_resolution_ladder_congested(
            false,
            Some(30),
            0,
            BandwidthUsage::Normal
        ));
        assert!(is_resolution_ladder_congested(
            false,
            Some(0),
            0,
            BandwidthUsage::Overusing
        ));
        // Paused session never counts as congested.
        assert!(!is_resolution_ladder_congested(
            true,
            Some(100),
            5,
            BandwidthUsage::Overusing
        ));
    }

    #[test]
    fn physical_low_refresh_warning_flags_30hz_physical_and_ignores_60hz_or_virtual() {
        let monitors = vec![
            MonitorDescriptor {
                device_name: r"\\.\DISPLAY1".to_string(),
                adapter_string: "4K Monitor".to_string(),
                is_primary: true,
                is_virtual: false,
                left: 0,
                top: 0,
                width: 3840,
                height: 2160,
                scale: 2,
                refresh_hz: 30,
            },
            MonitorDescriptor {
                device_name: r"\\.\DISPLAY2".to_string(),
                adapter_string: "Gaming Monitor".to_string(),
                is_primary: false,
                is_virtual: false,
                left: 3840,
                top: 0,
                width: 2560,
                height: 1440,
                scale: 1,
                refresh_hz: 144,
            },
            MonitorDescriptor {
                device_name: r"\\.\DISPLAY5".to_string(),
                adapter_string: "Virtual Display".to_string(),
                is_primary: false,
                is_virtual: true,
                left: 3840,
                top: 2160,
                width: 1920,
                height: 1080,
                scale: 1,
                refresh_hz: 30,
            },
        ];

        let warn_msg = physical_low_refresh_warning(&monitors, Some(r"\\.\DISPLAY1"), false)
            .expect("30Hz physical display must emit diagnostic warning");
        assert!(warn_msg.contains("3840x2160@30Hz"));
        assert!(warn_msg.contains("Virtual Display (VDD)"));

        // 144Hz physical display emits no warning.
        assert!(physical_low_refresh_warning(&monitors, Some(r"\\.\DISPLAY2"), false).is_none());

        // Virtual display never emits physical low-refresh warning.
        assert!(physical_low_refresh_warning(&monitors, Some(r"\\.\DISPLAY5"), true).is_none());
    }

    #[test]
    fn active_audio_bitrate_kbps_reports_opus_pcm16_and_muted_truthfully() {
        assert_eq!(active_audio_bitrate_kbps(true, AudioCodec::Opus), 128);
        assert_eq!(active_audio_bitrate_kbps(true, AudioCodec::Pcm16), 1_650);
        assert_eq!(active_audio_bitrate_kbps(false, AudioCodec::Opus), 0);
        assert_eq!(active_audio_bitrate_kbps(false, AudioCodec::Pcm16), 0);
    }

    #[test]
    fn resolution_ladder_upscale_requires_6000kbps_and_clean_link() {
        use vela_transport::rtc::BandwidthUsage;
        // 2-3 Mbps cellular WAN with 0% loss and 35ms RTT MUST NOT upscale back to 2240p!
        assert!(!is_resolution_ladder_healthy_for_upscale(
            false,
            Some(0),
            0,
            BandwidthUsage::Normal,
            35,
            2_000
        ));
        assert!(!is_resolution_ladder_healthy_for_upscale(
            false,
            Some(0),
            0,
            BandwidthUsage::Normal,
            35,
            5_999
        ));
        // >= 6000 kbps with low RTT (<100ms) and <=0.5% loss permits upscale.
        assert!(is_resolution_ladder_healthy_for_upscale(
            false,
            Some(0),
            0,
            BandwidthUsage::Normal,
            35,
            6_000
        ));
        assert!(is_resolution_ladder_healthy_for_upscale(
            false,
            Some(5),
            0,
            BandwidthUsage::Normal,
            99,
            12_000
        ));
        // Loss > 0.5%, RTT >= 100ms, Overusing, or paused still blocks upscale.
        assert!(!is_resolution_ladder_healthy_for_upscale(
            false,
            Some(6),
            0,
            BandwidthUsage::Normal,
            35,
            12_000
        ));
        assert!(!is_resolution_ladder_healthy_for_upscale(
            false,
            Some(0),
            0,
            BandwidthUsage::Normal,
            100,
            12_000
        ));
        assert!(!is_resolution_ladder_healthy_for_upscale(
            false,
            Some(0),
            0,
            BandwidthUsage::Overusing,
            35,
            12_000
        ));
        assert!(!is_resolution_ladder_healthy_for_upscale(
            true,
            Some(0),
            0,
            BandwidthUsage::Normal,
            35,
            12_000
        ));
    }

    #[test]
    fn request_keyframe_dedup_enforces_max_400ms_or_2x_rtt() {
        assert_eq!(
            compute_keyframe_request_cooldown(Duration::from_millis(20)),
            Duration::from_millis(400)
        );
        assert_eq!(
            compute_keyframe_request_cooldown(Duration::from_millis(200)),
            Duration::from_millis(400)
        );
        assert_eq!(
            compute_keyframe_request_cooldown(Duration::from_millis(260)),
            Duration::from_millis(520)
        );

        let mut dedup = KeyframeRequestDedup::new();
        let t0 = Instant::now();
        // First request always accepted.
        assert!(dedup.should_accept(t0, Duration::from_millis(30)));
        // Duplicate at +100ms / +399ms suppressed (400ms floor).
        assert!(!dedup.should_accept(t0 + Duration::from_millis(100), Duration::from_millis(30)));
        assert!(!dedup.should_accept(t0 + Duration::from_millis(399), Duration::from_millis(30)));
        // Accepted at +400ms.
        let t1 = t0 + Duration::from_millis(400);
        assert!(dedup.should_accept(t1, Duration::from_millis(30)));

        // High RTT (300ms -> 2*RTT = 600ms > 400ms): suppressed at +500ms, accepted at +600ms.
        assert!(!dedup.should_accept(t1 + Duration::from_millis(500), Duration::from_millis(300)));
        assert!(dedup.should_accept(t1 + Duration::from_millis(600), Duration::from_millis(300)));
    }

    #[tokio::test]
    async fn session_handshake_sets_hide_cursor_true_dedups_keyframe_bursts_and_refreshes_passive_geometry()
     {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::new());
        platform.retain_video_tx.store(true, Ordering::SeqCst);
        let geo = Arc::new(SharedDisplayGeometry::new());
        let mons = platform.monitors.lock().unwrap().clone();
        let snaps = crate::display::build_display_geometry_snapshots(&mons, 1, None);
        let _ = geo.bind_and_refresh(snaps, None, None);
        *platform.shared_geometry.lock().unwrap() = Some(Arc::clone(&geo));

        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());
        let plat_srv = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            let conn = Arc::new(server.accept().await.unwrap());
            handle_session(conn, plat_srv, status_tx).await
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "vivo-test".into(),
                width: 1200,
                height: 2600,
                scale: 2,
                orientation: Orientation::Portrait,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: Some("vivo-test".into()),
            })
            .await
            .unwrap();

        // Drain HelloAck, HostCapabilities, HostDisplaysUpdate, ScreenLockState.
        for _ in 0..4 {
            let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                .await
                .unwrap()
                .unwrap();
        }
        // Wait for initial video frame & verify initial VideoSessionRequest had hide_cursor=true from frame 0!
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();
        {
            let reqs = platform.video_requests.lock().unwrap();
            assert!(!reqs.is_empty());
            assert!(
                reqs[0].hide_cursor,
                "initial VideoSessionRequest on handshake must start with hide_cursor=true"
            );
        }

        // Negotiate DisplayGeometryV2.
        client
            .send_control(&ControlMessage::ProtocolExtensionCapabilities {
                version: 1,
                supports_desktop_state_v2: true,
                supports_display_geometry_v2: true,
            })
            .await
            .unwrap();
        // Drain the 3 negotiation responses (ProtocolExtensionCapabilities + DesktopStateV2 + DisplayGeometryV2).
        for _ in 0..3 {
            let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                .await
                .unwrap()
                .unwrap();
        }

        // Send a burst of 3 RequestKeyframe messages back-to-back -> server dedup must allow ONLY 1!
        let ctrl = platform
            .video_control
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .clone();
        let kf_before = ctrl.keyframe_generation();
        for _ in 0..3 {
            client
                .send_control(&ControlMessage::RequestKeyframe)
                .await
                .unwrap();
        }
        client
            .send_control(&ControlMessage::Ping { ts_us: 123_456 })
            .await
            .unwrap();
        let mut saw_pong = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !saw_pong {
            if let Ok(Ok(ControlMessage::Pong { ts_us: 123_456, .. })) =
                tokio::time::timeout(Duration::from_millis(200), client.recv_control()).await
            {
                saw_pong = true;
            }
        }
        assert!(saw_pong);
        assert_eq!(
            ctrl.keyframe_generation(),
            kf_before + 1,
            "3 back-to-back RequestKeyframe messages must be deduped to 1 IDR within 400ms cooldown"
        );

        // Rotate Portrait -> Landscape via SetOrientation -> verify capture restarts cleanly in Landscape.
        client
            .send_control(&ControlMessage::SetOrientation {
                orientation: Orientation::Landscape,
                width: 2240,
                height: 1056,
                scale: 2,
            })
            .await
            .unwrap();
        let mut saw_landscape_display = false;
        let deadline2 = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline2 && !saw_landscape_display {
            if let Ok(Ok(ControlMessage::DisplayChanged { width, height, .. })) =
                tokio::time::timeout(Duration::from_millis(250), client.recv_control()).await
                && width > height
            {
                saw_landscape_display = true;
            }
        }
        assert!(
            saw_landscape_display,
            "SetOrientation Landscape must emit Landscape DisplayChanged"
        );

        // Wait for first post-SetOrientation video frame so video_pump has cleared awaiting_post_switch_idr.
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();

        // Inject a passive capture dimension change frame (1920x886) and verify BOTH
        // SharedDisplayGeometry is refreshed AND DisplayGeometryV2 is pushed to the negotiated client!
        let epoch_before = geo.epoch();
        let v_tx = platform
            .retained_video_tx
            .lock()
            .unwrap()
            .clone()
            .expect("retained video_tx");
        v_tx.send(EncodedVideoFrame {
            header: VideoFrameHeader {
                gop_id: 2,
                frame_id: 10,
                pts_us: 500_000,
                width: 1920,
                height: 886,
                codec: VideoCodec::Hevc,
                flags: VIDEO_FLAG_KEYFRAME,
            },
            payload: Bytes::from_static(&[0x00, 0x00, 0x00, 0x01, 0x26]),
            encode_us: 800,
            acquired_at: None,
        })
        .await
        .unwrap();

        let mut saw_passive_display_changed = false;
        let mut saw_passive_geometry_v2 = false;
        let deadline3 = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline3
            && !(saw_passive_display_changed && saw_passive_geometry_v2)
        {
            if let Ok(Ok(msg)) =
                tokio::time::timeout(Duration::from_millis(250), client.recv_control()).await
            {
                match msg {
                    ControlMessage::DisplayChanged {
                        width: 1920,
                        height: 886,
                        ..
                    } => saw_passive_display_changed = true,
                    ControlMessage::DisplayGeometryV2 { displays, .. } if !displays.is_empty() => {
                        saw_passive_geometry_v2 = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(
            saw_passive_display_changed,
            "passive capture dimension change must emit DisplayChanged"
        );
        assert!(
            saw_passive_geometry_v2,
            "passive capture dimension change must push DisplayGeometryV2 to negotiated clients"
        );
        assert!(
            geo.epoch() > epoch_before,
            "passive capture dimension change must refresh SharedDisplayGeometry"
        );

        drop(v_tx);
        drop(client);
        let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
    }

    #[tokio::test]
    async fn session_audio_bitrate_tracks_enable_mute_and_unified_opus_transitions() {
        struct AudioBitratePlatform {
            audio_tx: Mutex<Option<crate::audio::AudioRingSender>>,
        }

        impl HostPlatform for AudioBitratePlatform {
            fn host_name(&self) -> String {
                "AudioBitrateHost".into()
            }
            fn p2p_endpoint_id(&self) -> String {
                String::new()
            }
            fn downloads_dir(&self) -> PathBuf {
                std::env::temp_dir()
            }
            fn display_status(&self) -> DisplayModeStatus {
                DisplayModeStatus::default()
            }
            fn clipboard_sync_enabled(&self) -> bool {
                false
            }
            fn inject_input(&self, _event: &InputEvent) {}
            fn inject_fast_input(&self, _pkt: &FastInputPacket) {}
            fn switch_space(&self, _direction: i8) {}
            fn pinch_zoom(&self, _scale_delta: f32, _x_norm: f32, _y_norm: f32) {}
            fn list_windows(&self) -> Vec<WindowInfo> {
                Vec::new()
            }
            fn pull_window(&self, _window_id: u32) {}
            fn return_window(&self, _window_id: u32) {}
            fn return_all_windows(&self) {}
            fn focus_window(&self, _window_id: u32) {}
            fn set_clipboard_text(&self, _text: &str) {}
            fn set_clipboard_image(&self, _mime: &str, _bytes: &[u8]) {}
            fn start_audio_stream(
                &self,
                tx: crate::audio::AudioRingSender,
                _frame_10ms: Arc<AtomicBool>,
            ) {
                *self.audio_tx.lock().unwrap() = Some(tx);
            }
            fn stop_audio_stream(&self) {
                let _ = self.audio_tx.lock().unwrap().take();
            }
        }

        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(AudioBitratePlatform {
            audio_tx: Mutex::new(None),
        });
        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());
        let (sess_tx, sess_rx) = tokio::sync::oneshot::channel::<Arc<VelaSession>>();

        let srv_ref = Arc::clone(&server);
        let plat_ref = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            let sess = Arc::new(srv_ref.accept().await.unwrap());
            let _ = sess_tx.send(Arc::clone(&sess));
            let _ = handle_session_with_options(
                sess,
                plat_ref,
                status_tx,
                Duration::ZERO,
                Arc::new(AtomicBool::new(false)),
                false,
                None,
            )
            .await;
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 101 })
            .await
            .unwrap();
        let server_session = sess_rx.await.unwrap();
        let pong = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(pong, ControlMessage::Pong { ts_us: 101, .. }));

        // 1. Freshly connected session with audio disabled must account 0 kbps (not 96 kbps default).
        assert_eq!(server_session.audio_bitrate_kbps(), 0);

        // 2. Enabling audio on LAN/loopback accounts 128 kbps (unified RestrictedLowDelay Opus)
        //    immediately and transcodes 48kHz stereo PCM16 into Opus on the wire.
        client
            .send_control(&ControlMessage::AudioControl { enabled: true })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 102 })
            .await
            .unwrap();
        let pong = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(pong, ControlMessage::Pong { ts_us: 102, .. }));
        assert_eq!(server_session.audio_bitrate_kbps(), 128);

        let a_tx = platform
            .audio_tx
            .lock()
            .unwrap()
            .clone()
            .expect("audio_tx must be active");
        assert!(a_tx.push(
            AudioFrameHeader {
                seq: 1,
                pts_us: 20_000,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Pcm16,
            },
            Bytes::from(vec![0u8; 3_840]),
            false,
        ));
        let media_opus = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            media_opus,
            ReceivedMedia::Audio { header, .. } if header.codec == AudioCodec::Opus
        ));
        assert_eq!(server_session.audio_bitrate_kbps(), 128);

        // 3. Pre-encoded Opus packet stays 128 kbps on wire.
        assert!(a_tx.push(
            AudioFrameHeader {
                seq: 2,
                pts_us: 40_000,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Opus,
            },
            Bytes::from_static(&[0xFC, 0x10, 0x20, 0x30]),
            false,
        ));
        let media_opus2 = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            media_opus2,
            ReceivedMedia::Audio { header, .. } if header.codec == AudioCodec::Opus
        ));
        assert_eq!(server_session.audio_bitrate_kbps(), 128);

        // 4. Path-roam helper reconciles unified Opus (128) across WAN & LAN on active audio,
        //    and preserves 0 when muted.
        let tracked_kbps = AtomicU32::new(1_650);
        assert_eq!(
            sync_session_audio_bitrate_on_path_change(&server_session, &tracked_kbps, true),
            128
        );
        assert_eq!(server_session.audio_bitrate_kbps(), 128);
        assert_eq!(
            sync_session_audio_bitrate_on_path_change(&server_session, &tracked_kbps, false),
            128
        );
        assert_eq!(server_session.audio_bitrate_kbps(), 128);
        let muted_kbps = AtomicU32::new(0);
        assert_eq!(
            sync_session_audio_bitrate_on_path_change(&server_session, &muted_kbps, true),
            0
        );
        assert_eq!(server_session.audio_bitrate_kbps(), 0);
        // Restore active state before testing AudioControl mute end-to-end.
        server_session.set_audio_bitrate_kbps(128);

        // 5. Disabling audio (mute) drops VelaSession audio bitrate accounting back to 0 kbps.
        a_tx.close();
        drop(a_tx);
        client
            .send_control(&ControlMessage::AudioControl { enabled: false })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 103 })
            .await
            .unwrap();
        let pong = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(pong, ControlMessage::Pong { ts_us: 103, .. }));
        assert_eq!(server_session.audio_bitrate_kbps(), 0);

        drop(client);
        let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
    }

    #[tokio::test]
    async fn media_capabilities_v2_advertises_limited_range_and_never_emits_unlocked_still_pngs() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::new());
        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());
        let plat_srv = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            let conn = Arc::new(server.accept().await.unwrap());
            handle_session(conn, plat_srv, status_tx).await
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Android-NDK-Client".into(),
                width: 1920,
                height: 1080,
                scale: 1,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        for _ in 0..4 {
            let _ = client.recv_control().await.unwrap();
        }
        // Initial media MUST be video ONLY (zero unlocked desktop StillFrame PNGs!).
        let initial_media = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(initial_media, ReceivedMedia::Video { .. }),
            "expected initial video IDR, got {initial_media:?}"
        );
        let unexpected_initial_still =
            tokio::time::timeout(Duration::from_millis(120), client.recv_media()).await;
        assert!(
            !matches!(
                unexpected_initial_still,
                Ok(Ok(ReceivedMedia::Still { .. }))
            ),
            "unlocked desktop StillFrame PNG MUST NEVER be emitted"
        );

        // Negotiate ProtocolExtensionCapabilities v5 -> host advertises MediaCapabilitiesV2(color_range="limited").
        client
            .send_control(&ControlMessage::ProtocolExtensionCapabilities {
                version: PROTOCOL_EXTENSION_VERSION_V5,
                supports_desktop_state_v2: false,
                supports_display_geometry_v2: false,
            })
            .await
            .unwrap();
        let mut saw_ext_v5 = false;
        let mut saw_limited_range = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !(saw_ext_v5 && saw_limited_range) && Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(500), client.recv_control())
                .await
                .unwrap()
                .unwrap()
            {
                ControlMessage::ProtocolExtensionCapabilities { version, .. }
                    if version >= PROTOCOL_EXTENSION_VERSION_V5 =>
                {
                    saw_ext_v5 = true;
                }
                ControlMessage::MediaCapabilitiesV2 {
                    color_range: Some(ref r),
                    ..
                } if r == "limited" => {
                    saw_limited_range = true;
                }
                _ => {}
            }
        }
        assert!(saw_ext_v5 && saw_limited_range);

        // Even if a legacy client sends `supports_unlocked_still_overlay: Some(true)` (wire-compat
        // field), host accepts it cleanly and STILL emits ZERO unlocked desktop StillFrame PNGs!
        client
            .send_control(&ControlMessage::MediaCapabilitiesV2 {
                supports_unlocked_still_overlay: Some(true),
                color_range: None,
                media_flags: 0,
            })
            .await
            .unwrap();
        // Trigger a fresh capture restart (resolution/orientation change) and assert video arrives
        // with ZERO unlocked StillFrame PNGs.
        client
            .send_control(&ControlMessage::SetOrientation {
                orientation: Orientation::Portrait,
                width: 1080,
                height: 1920,
                scale: 1,
            })
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .unwrap()
            .unwrap();

        let first_after = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(first_after, ReceivedMedia::Video { .. }),
            "expected video frame after restart, got {first_after:?}"
        );
        let unexpected_still =
            tokio::time::timeout(Duration::from_millis(180), client.recv_media()).await;
        assert!(
            !matches!(unexpected_still, Ok(Ok(ReceivedMedia::Still { .. }))),
            "unlocked desktop StillFrame PNG MUST NOT be emitted even when legacy client advertises supports_unlocked_still_overlay == true"
        );

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
    }

    #[tokio::test]
    async fn prelogon_enforces_primary_only_invariant_handles_unlock_session_request_and_restores_vdd_on_interactive()
     {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::new());
        let geo = Arc::new(SharedDisplayGeometry::new());
        *platform.shared_geometry.lock().unwrap() = Some(Arc::clone(&geo));
        *platform.initial_lock.lock().unwrap() = crate::lock_screen::resolve_lock_state_v3(
            Some("Winlogon"),
            false,
            false,
            None,
            None,
            None,
            true,
            "alice".into(),
        );

        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());
        let srv_ref = Arc::clone(&server);
        let plat_ref = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            let sess = Arc::new(srv_ref.accept().await.unwrap());
            handle_session(sess, plat_ref, status_tx).await.unwrap();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "AndroidTablet".into(),
                width: 1600,
                height: 2560,
                scale: 2,
                orientation: Orientation::Portrait,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: Some("tab-prelogon".into()),
            })
            .await
            .unwrap();

        // 1. On PreLogon Hello: ZERO `ensure_virtual_display` calls, ZERO `WgcMfPipeline` starts,
        //    HelloAck uses Primary (2560x1440), and HostDisplaysUpdate advertises primary-only (`virtual_supported=false`)!
        let ack = client.recv_control().await.unwrap();
        assert!(matches!(
            ack,
            ControlMessage::HelloAck {
                display_width: 2560,
                display_height: 1440,
                ..
            }
        ));
        let _ = client.recv_control().await.unwrap(); // HostCapabilities
        let displays = client.recv_control().await.unwrap();
        assert!(matches!(
            displays,
            ControlMessage::HostDisplaysUpdate {
                ref displays,
                ref active_display_id,
                virtual_supported: false,
            } if displays.len() == 1 && active_display_id == "primary"
        ));
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::ScreenLockState {
                locked: true,
                screen_sharing_available: true,
                ref suggested_username,
            } if suggested_username == "alice"
        ));
        assert!(
            platform.vdd_specs.lock().unwrap().is_empty(),
            "PreLogon must NEVER invoke ensure_virtual_display"
        );
        assert!(
            platform.video_requests.lock().unwrap().is_empty(),
            "PreLogon must NEVER start wasted WgcMfPipeline"
        );

        // 2. Negotiate ProtocolExtensionCapabilities v3 -> ack is v5, DesktopStateV2 reports PreLogon,
        //    and host MUST NOT send MediaCapabilitiesV2 (disc 67) to a v3 peer!
        client
            .send_control(&ControlMessage::ProtocolExtensionCapabilities {
                version: vela_protocol::PROTOCOL_EXTENSION_VERSION_V3,
                supports_desktop_state_v2: true,
                supports_display_geometry_v2: true,
            })
            .await
            .unwrap();
        let mut saw_ext_ack = false;
        let mut saw_prelogon = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !(saw_ext_ack && saw_prelogon) && Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(500), client.recv_control())
                .await
                .unwrap()
                .unwrap()
            {
                ControlMessage::ProtocolExtensionCapabilities {
                    version: PROTOCOL_EXTENSION_VERSION_V5,
                    ..
                } => {
                    saw_ext_ack = true;
                }
                ControlMessage::MediaCapabilitiesV2 { .. } => {
                    panic!("host must never send MediaCapabilitiesV2 (V5) to a V3 peer");
                }
                ControlMessage::DesktopStateV2 {
                    state: vela_protocol::DesktopStateKind::PreLogon,
                    ref suggested_username,
                    ..
                } if suggested_username == "alice" => {
                    saw_prelogon = true;
                }
                _ => {}
            }
        }
        assert!(saw_ext_ack && saw_prelogon);

        // 3. SetOrientation & DisplayTargetControl("virtual") while PreLogon save desired spec
        //    WITHOUT calling ensure_virtual_display or starting WgcMfPipeline.
        client
            .send_control(&ControlMessage::SetOrientation {
                orientation: Orientation::Portrait,
                width: 1200,
                height: 2600,
                scale: 2,
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::DisplayTargetControl {
                target: "virtual".into(),
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::UnlockSessionRequest {
                request_id: 91,
                username: "alice".into(),
                secret: "Pin8899".into(),
                auto_submit: true,
            })
            .await
            .unwrap();
        loop {
            if let ControlMessage::UnlockSessionResponse {
                request_id: 91,
                accepted: true,
                error_code: None,
                ..
            } = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                .await
                .unwrap()
                .unwrap()
            {
                break;
            }
        }
        assert!(platform.vdd_specs.lock().unwrap().is_empty());
        assert!(platform.video_requests.lock().unwrap().is_empty());
        let unlock_deadline = Instant::now() + Duration::from_secs(1);
        while platform.unlock_texts.lock().unwrap().is_empty() && Instant::now() < unlock_deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            *platform.unlock_texts.lock().unwrap(),
            vec![("Pin8899".to_string(), true, true)]
        );

        // 4. Transition PreLogon -> Interactive: stops LockGdiPump, materializes desired Portrait VDD
        //    (1200x2600) via ensure_virtual_display, starts WgcMfPipeline, and rejects further UnlockSessionRequest!
        let lock_tx = platform.lock_tx.lock().unwrap().clone().unwrap();
        lock_tx.send(LockStateSnapshot::default()).await.unwrap();

        let vdd_deadline = Instant::now() + Duration::from_secs(2);
        while (platform.vdd_specs.lock().unwrap().is_empty()
            || platform.video_requests.lock().unwrap().is_empty())
            && Instant::now() < vdd_deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(platform.vdd_specs.lock().unwrap().len(), 1);
        assert_eq!(platform.vdd_specs.lock().unwrap()[0].width, 1200);
        assert_eq!(platform.vdd_specs.lock().unwrap()[0].height, 2600);
        assert_eq!(platform.video_requests.lock().unwrap().len(), 1);

        client
            .send_control(&ControlMessage::UnlockSessionRequest {
                request_id: 92,
                username: String::new(),
                secret: "LatePin".into(),
                auto_submit: true,
            })
            .await
            .unwrap();
        loop {
            if let ControlMessage::UnlockSessionResponse {
                request_id: 92,
                accepted: false,
                error_code: Some(ref code),
                ..
            } = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                .await
                .unwrap()
                .unwrap()
                && code == "HOST_NOT_LOCKED"
            {
                break;
            }
        }

        // Win+L can leave the lock curtain on Default. Offer SAS, never accept
        // credentials there, even after the stable lock notification.
        let curtain = LockStateSnapshot {
            state: crate::lock_screen::DesktopState::Locked,
            locked: true,
            desktop_name: "Default".into(),
            service_unlock_available: true,
            ..Default::default()
        };
        lock_tx.send(curtain).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let ControlMessage::DesktopStateV2 {
                    state: vela_protocol::DesktopStateKind::Locked,
                    desktop_name,
                    can_send_sas,
                    input_frozen,
                    ..
                } = client.recv_control().await.unwrap()
                {
                    assert_eq!(desktop_name, "Default");
                    assert!(can_send_sas && input_frozen);
                    break;
                }
            }
            let sas = InputEvent::Key {
                mac_keycode: crate::lock_screen::MAC_KEYCODE_FORWARD_DELETE,
                modifiers: crate::keymap::mac_modifiers::CONTROL
                    | crate::keymap::mac_modifiers::OPTION,
                down: true,
            };
            client
                .send_control(&ControlMessage::Input(sas.clone()))
                .await
                .unwrap();
            client
                .send_control(&ControlMessage::UnlockSessionRequest {
                    request_id: 93,
                    username: String::new(),
                    secret: "MustNotType".into(),
                    auto_submit: true,
                })
                .await
                .unwrap();
            loop {
                if let ControlMessage::UnlockSessionResponse {
                    request_id: 93,
                    accepted,
                    error_code,
                    ..
                } = client.recv_control().await.unwrap()
                {
                    assert!(!accepted);
                    assert_eq!(error_code.as_deref(), Some("WINLOGON_NOT_READY"));
                    break;
                }
            }
            assert!(platform.inputs.lock().unwrap().contains(&sas));
            assert_eq!(platform.unlock_texts.lock().unwrap().len(), 1);
        })
        .await
        .expect("lock curtain and SAS response");

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
    }

    #[tokio::test]
    async fn double_esc_emergency_stop_mounts_only_for_agent_flushes_agent_error_then_closes() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let token = server.active_pairing_token();

        let platform = Arc::new(MockPlatform::new());
        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());

        let srv = Arc::clone(&server);
        let plat = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            let sess = Arc::new(srv.accept().await.unwrap());
            let _ = handle_session(sess, plat, status_tx).await;
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();

        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Vela Agent CLI".into(),
                width: 1440,
                height: 900,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: token,
                client_id: Some("agent-emergency-test".into()),
            })
            .await
            .unwrap();

        // Wait for HelloAck before capabilities; non-agent phase has 0 hooks mounted.
        loop {
            if matches!(
                tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                    .await
                    .unwrap()
                    .unwrap(),
                ControlMessage::HelloAck { .. }
            ) {
                break;
            }
        }
        assert_eq!(platform.emergency_stop_starts.load(Ordering::SeqCst), 0);

        // Announce form_factor="agent" -> mounts session-scoped Double-Esc monitor.
        client
            .send_control(&ControlMessage::ClientCapabilities {
                max_refresh_hz: 60,
                form_factor: "agent".into(),
                display_placement: "right".into(),
                supports_hevc_10bit: false,
                supports_hevc_444: false,
                supports_client_cursor: false,
                supports_stylus: false,
                supports_client_mic: false,
                color_primaries: None,
                color_transfer: None,
            })
            .await
            .unwrap();

        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while platform.emergency_stop_starts.load(Ordering::SeqCst) == 0
            && Instant::now() < wait_deadline
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(platform.emergency_stop_starts.load(Ordering::SeqCst), 1);

        // Trigger Double-Esc emergency stop -> must clear input, flush AgentError("EMERGENCY_STOP")
        // over Stream 0 BEFORE closing QUIC, and complete cleanly within <200ms.
        let trigger_tx = platform
            .emergency_stop_tx
            .lock()
            .unwrap()
            .clone()
            .expect("agent session must have emergency stop channel mounted");
        let t_trigger = Instant::now();
        trigger_tx.send(()).await.unwrap();

        let err_msg = loop {
            match tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                .await
                .unwrap()
                .expect("client must receive EMERGENCY_STOP AgentError before QUIC close")
            {
                ControlMessage::AgentError {
                    request_id,
                    code,
                    message,
                    retryable,
                } => break (request_id, code, message, retryable),
                _ => continue,
            }
        };
        assert_eq!(err_msg.0, 0);
        assert_eq!(err_msg.1, "EMERGENCY_STOP");
        assert_eq!(err_msg.2, "Double-Esc emergency stop");
        assert!(!err_msg.3);
        assert!(
            t_trigger.elapsed() < Duration::from_millis(200),
            "emergency stop delivery exceeded budget: {:?}",
            t_trigger.elapsed()
        );

        // Next recv must observe clean connection close from host.
        let close_res = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .unwrap();
        assert!(
            close_res.is_err(),
            "host must close QUIC session after flushing EMERGENCY_STOP"
        );

        srv_task.await.unwrap();
        assert!(platform.release_all_keys_count.load(Ordering::SeqCst) >= 1);
        assert!(platform.emergency_stop_stops.load(Ordering::SeqCst) >= 1);
        server.close();
    }

    #[test]
    fn clamped_latest_abr_bitrate_kbps_clamps_floor_and_recovers_poisoned_lock() {
        let low = Mutex::new(AbrAction {
            target_bitrate_kbps: 750,
            target_fps: 60,
        });
        assert_eq!(clamped_latest_abr_bitrate_kbps(&low), 800);

        let wan_low = Mutex::new(AbrAction {
            target_bitrate_kbps: 1_200,
            target_fps: 60,
        });
        assert_eq!(clamped_latest_abr_bitrate_kbps(&wan_low), 1_200);

        let high = Mutex::new(AbrAction {
            target_bitrate_kbps: 14_500,
            target_fps: 120,
        });
        assert_eq!(clamped_latest_abr_bitrate_kbps(&high), 14_500);

        // SetOrientation / pipeline restarts must preserve active WAN 60fps instead of booting MFT at 120fps.
        assert_eq!(resolve_active_abr_fps(&wan_low, 120), 60);
        assert_eq!(resolve_active_abr_fps(&high, 120), 120);
        assert_eq!(resolve_active_abr_fps(&high, 60), 60);

        let poisoned = Arc::new(Mutex::new(AbrAction {
            target_bitrate_kbps: 1_200,
            target_fps: 60,
        }));
        let poisoned_clone = Arc::clone(&poisoned);
        let _ = std::thread::spawn(move || {
            let _guard = poisoned_clone.lock().unwrap();
            panic!("intentional poison");
        })
        .join();
        assert!(poisoned.is_poisoned());
        assert_eq!(clamped_latest_abr_bitrate_kbps(&poisoned), 1_200);
        // Sustainable RTC video budget deducts audio, ~3.5% headers, and active FEC parity.
        assert_eq!(sustainable_rtc_video_budget_kbps(9_720, 128, 8), 8_570);
        assert_eq!(sustainable_rtc_video_budget_kbps(9_720, 128, 25), 7_404);
        assert_eq!(sustainable_rtc_video_budget_kbps(700, 128, 30), 600);
    }

    #[test]
    fn apply_abr_action_to_capture_control_pushes_immediately_deduplicates_and_handles_roam_reset()
    {
        let latest_abr = Mutex::new(AbrAction {
            target_bitrate_kbps: 6_000,
            target_fps: 60,
        });
        let ctrl = CaptureControl::new(60, 6_000, false);
        let shared_ctrl = Mutex::new(Some(Arc::clone(&ctrl)));
        let mut last_applied: Option<AbrAction> = None;
        let kf_gen0 = ctrl.keyframe_generation();

        // 1. Initial event-driven push updates latest_abr + CaptureControl immediately.
        let probe_up = AbrAction {
            target_bitrate_kbps: 6_450,
            target_fps: 60,
        };
        assert!(apply_abr_action_to_capture_control(
            probe_up,
            &latest_abr,
            &shared_ctrl,
            &mut last_applied,
            None,
            false,
        ));
        assert_eq!(*latest_abr.lock().unwrap(), probe_up);
        assert_eq!(ctrl.target_bitrate_kbps(), 6_450);
        assert_eq!(ctrl.target_fps(), 60);
        assert_eq!(ctrl.keyframe_generation(), kf_gen0);

        // 2. Identical follow-up poll is deduplicated (`false`).
        assert!(!apply_abr_action_to_capture_control(
            probe_up,
            &latest_abr,
            &shared_ctrl,
            &mut last_applied,
            None,
            false,
        ));

        // 3. Roam reset updates `is_wan` and bumps keyframe generation even if action matches.
        assert!(!apply_abr_action_to_capture_control(
            probe_up,
            &latest_abr,
            &shared_ctrl,
            &mut last_applied,
            Some(true),
            true,
        ));
        assert!(ctrl.is_wan());
        assert_eq!(ctrl.keyframe_generation(), kf_gen0 + 1);

        // 4. Pre-Hello / mid-restart `None` shared_ctrl updates `latest_abr` without latching
        //    `last_applied`, so the first sync after `CaptureControl` attaches still applies.
        let unmounted: Mutex<Option<Arc<CaptureControl>>> = Mutex::new(None);
        let pre_hello = AbrAction {
            target_bitrate_kbps: 9_200,
            target_fps: 60,
        };
        assert!(!apply_abr_action_to_capture_control(
            pre_hello,
            &latest_abr,
            &unmounted,
            &mut last_applied,
            None,
            false,
        ));
        assert_eq!(*latest_abr.lock().unwrap(), pre_hello);
        assert_eq!(last_applied, None);

        let fresh_ctrl = CaptureControl::new(60, 5_000, false);
        *unmounted.lock().unwrap() = Some(Arc::clone(&fresh_ctrl));
        assert!(apply_abr_action_to_capture_control(
            pre_hello,
            &latest_abr,
            &unmounted,
            &mut last_applied,
            None,
            false,
        ));
        assert_eq!(fresh_ctrl.target_bitrate_kbps(), 9_200);
    }

    #[tokio::test]
    async fn session_subscribe_abr_action_pushes_to_capture_control_without_250ms_poll_lag() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let token = server.active_pairing_token();
        let srv = Arc::clone(&server);
        let accept_task = tokio::spawn(async move { Arc::new(srv.accept().await.unwrap()) });
        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "AbrSubscribePushTest".into(),
                width: 1920,
                height: 1080,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: token,
                client_id: Some("abr-subscribe-push-test".into()),
            })
            .await
            .unwrap();
        let session = accept_task.await.unwrap();
        let _ = session.set_abr_caps(ABR_HARD_MAX_KBPS, 60);
        session.seed_abr_cold_start(5_000, 60);

        let latest_abr = Arc::new(Mutex::new(session.current_abr_action()));
        let ctrl = CaptureControl::new(60, 5_000, false);
        let shared_ctrl = Arc::new(Mutex::new(Some(Arc::clone(&ctrl))));
        let mut abr_rx = session.subscribe_abr_action();

        let latest_bg = Arc::clone(&latest_abr);
        let ctrl_bg = Arc::clone(&shared_ctrl);
        let watcher = tokio::spawn(async move {
            let mut last_applied = None;
            if abr_rx.changed().await.is_ok() {
                let pushed = *abr_rx.borrow_and_update();
                let _ = apply_abr_action_to_capture_control(
                    pushed,
                    &latest_bg,
                    &ctrl_bg,
                    &mut last_applied,
                    None,
                    false,
                );
            }
        });

        let t0 = Instant::now();
        session.seed_abr_rate(8_750, 60);
        tokio::time::timeout(Duration::from_millis(50), watcher)
            .await
            .expect("subscribe_abr_action must push in << 250ms")
            .unwrap();
        assert!(
            t0.elapsed() < Duration::from_millis(50),
            "expected <50ms event-driven push, took {:?}",
            t0.elapsed()
        );
        assert_eq!(ctrl.target_bitrate_kbps(), 8_750);
        assert_eq!(latest_abr.lock().unwrap().target_bitrate_kbps, 8_750);

        client.close();
        session.close();
        server.close();
    }

    #[tokio::test]
    async fn capture_resync_keeps_live_bitrate_changes_but_explicit_restart_replaces_the_worker() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let token = server.active_pairing_token();

        let srv = Arc::clone(&server);
        let accept_task = tokio::spawn(async move { Arc::new(srv.accept().await.unwrap()) });
        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "RestartHelperTest".into(),
                width: 1920,
                height: 1080,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: token,
                client_id: Some("restart-helper-test".into()),
            })
            .await
            .unwrap();
        let session = accept_task.await.unwrap();

        let mock_platform = Arc::new(MockPlatform::new());
        let platform: Arc<dyn HostPlatform> = mock_platform.clone();
        let telemetry: Option<Arc<SessionTelemetry>> = None;
        let latest_abr = Arc::new(Mutex::new(AbrAction {
            target_bitrate_kbps: 12_000,
            target_fps: 60,
        }));
        let (capture_target_tx, _capture_target_rx) =
            mpsc::unbounded_channel::<CaptureTargetEvent>();
        let (keyframe_unfrozen_tx, _keyframe_unfrozen_rx) = mpsc::channel::<u64>(4);

        let initial_lock = platform.probe_lock_state();
        let mut video_handles = ActiveVideoHandles::new(
            Arc::new(AtomicBool::new(false)),
            Arc::new(DesktopCoordinator::new(
                1,
                &initial_lock,
                DesktopCapabilities::from_system_privilege(initial_lock.service_unlock_available),
            )),
            keyframe_unfrozen_tx,
            Arc::new(Mutex::new((0, false, false))),
            Arc::new(AtomicBool::new(false)),
        );
        let ctx = VideoRestartContext {
            session: &session,
            platform: &platform,
            telemetry: &telemetry,
            latest_abr: &latest_abr,
            capture_target_tx: &capture_target_tx,
        };

        let request = |fps| VideoSessionRequest {
            width: 1920,
            height: 1080,
            fps,
            bitrate_kbps: clamped_latest_abr_bitrate_kbps(&latest_abr),
            codec: VideoCodec::Hevc,
            hide_cursor: true,
            color_mode: VideoColorMode::Sdr8Bit420,
            target_device_name: Some(r"\\.\DISPLAY1".to_string()),
        };
        let profile = CaptureColorProfile::Sdr8Bit420Bt709;
        video_handles
            .restart(&ctx, request(60), 2, profile, RestartPolicy::IfChanged)
            .await;
        let original = Arc::clone(video_handles.control().unwrap());

        // ABR changes the live bitrate without replacing the capture worker.
        latest_abr.lock().unwrap().target_bitrate_kbps = 9_000;
        original.set_target_bitrate_kbps(9_000);
        video_handles
            .restart(&ctx, request(60), 2, profile, RestartPolicy::IfChanged)
            .await;
        assert!(Arc::ptr_eq(&original, video_handles.control().unwrap()));
        assert!(!original.is_stopped());

        video_handles
            .restart(&ctx, request(60), 2, profile, RestartPolicy::Always)
            .await;
        assert!(original.is_stopped());
        let replacement = Arc::clone(video_handles.control().unwrap());
        video_handles
            .restart(&ctx, request(120), 2, profile, RestartPolicy::IfChanged)
            .await;
        assert!(replacement.is_stopped());
        assert_eq!(mock_platform.video_requests.lock().unwrap().len(), 3);
        assert_eq!(video_handles.control().unwrap().target_fps(), 120);

        video_handles.stop().await;
        server.close();
    }

    #[test]
    fn lock_still_pump_gate_deduplicates_static_frames_backs_off_and_paces_wan() {
        let mut gate = LockStillPumpGate::new();
        let frame_a = EncodedStillFrame {
            header: StillFrameHeader {
                gop_id: 1,
                frame_id: 1,
                width: 1920,
                height: 1080,
                format: StillFormat::Jpeg,
            },
            payload: Bytes::from_static(b"\xFF\xD8frame-a\xFF\xD9"),
        };
        let frame_a_next_id = EncodedStillFrame {
            header: StillFrameHeader {
                gop_id: 1,
                frame_id: 2,
                width: 1920,
                height: 1080,
                format: StillFormat::Jpeg,
            },
            payload: Bytes::from_static(b"\xFF\xD8frame-a\xFF\xD9"),
        };
        let frame_b = EncodedStillFrame {
            header: StillFrameHeader {
                gop_id: 1,
                frame_id: 3,
                width: 1920,
                height: 1080,
                format: StillFormat::Jpeg,
            },
            payload: Bytes::from_static(b"\xFF\xD8frame-b-changed\xFF\xD9"),
        };

        let fp_a1 = lock_still_content_fingerprint(&frame_a);
        let fp_a2 = lock_still_content_fingerprint(&frame_a_next_id);
        let fp_b = lock_still_content_fingerprint(&frame_b);
        assert_eq!(
            fp_a1, fp_a2,
            "identical pixels with incremented frame_id must hash identically"
        );
        assert_ne!(fp_a1, fp_b);

        // First frame emits immediately at active cadence.
        assert!(gate.should_emit(fp_a1));
        gate.record_emitted(fp_a1);
        assert_eq!(
            gate.next_poll_interval(Duration::from_millis(10)),
            LOCK_GDI_FALLBACK_INTERVAL
        );

        // Identical static frames are suppressed and back off polling to idle cadence after 2 ticks.
        assert!(!gate.should_emit(fp_a2));
        gate.record_unchanged();
        assert_eq!(
            gate.next_poll_interval(Duration::from_millis(10)),
            LOCK_GDI_FALLBACK_INTERVAL
        );
        assert!(!gate.should_emit(fp_a2));
        gate.record_unchanged();
        assert_eq!(
            gate.next_poll_interval(Duration::from_millis(10)),
            LOCK_GDI_IDLE_POLL_INTERVAL
        );

        // Slow WAN send (250ms) paces next poll to 500ms (>=50% Stream-0 headroom), capped at 1000ms.
        assert_eq!(
            gate.next_poll_interval(Duration::from_millis(250)),
            Duration::from_millis(500)
        );
        assert_eq!(
            gate.next_poll_interval(Duration::from_millis(900)),
            LOCK_GDI_MAX_PACED_INTERVAL
        );

        // Pixel change emits immediately and resets back to active cadence.
        assert!(gate.should_emit(fp_b));
        gate.record_emitted(fp_b);
        assert_eq!(
            gate.next_poll_interval(Duration::from_millis(15)),
            LOCK_GDI_FALLBACK_INTERVAL
        );
        // During UAC SecurePrompt, active cadence speeds up to 100ms while preserving WAN pacing.
        assert_eq!(
            gate.next_poll_interval_for_state(Duration::from_millis(15), true),
            UAC_GDI_ACTIVE_INTERVAL
        );
        assert_eq!(
            gate.next_poll_interval_for_state(Duration::from_millis(250), true),
            Duration::from_millis(500)
        );
    }

    #[tokio::test]
    async fn lock_gdi_pump_emits_once_on_static_screen_and_immediately_on_change() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let token = server.active_pairing_token();

        let srv = Arc::clone(&server);
        let accept_task = tokio::spawn(async move { Arc::new(srv.accept().await.unwrap()) });
        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "LockGdiDedupTest".into(),
                width: 1920,
                height: 1080,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: token,
                client_id: Some("lock-gdi-dedup-test".into()),
            })
            .await
            .unwrap();
        let session = accept_task.await.unwrap();

        let platform = Arc::new(MockPlatform::new());
        *platform.lock_screen_payload_override.lock().unwrap() = Some((
            StillFormat::Jpeg,
            Bytes::from_static(b"\xFF\xD8static-lock-screen\xFF\xD9"),
        ));
        let locked_snap = LockStateSnapshot {
            locked: true,
            state: DesktopState::Locked,
            desktop_name: "Winlogon".into(),
            service_unlock_available: true,
            ..LockStateSnapshot::default()
        };
        let coord = Arc::new(DesktopCoordinator::new(
            1,
            &locked_snap,
            DesktopCapabilities::from_system_privilege(true),
        ));
        let (unfrozen_tx, _unfrozen_rx) = mpsc::channel::<u64>(4);
        let pump = LockGdiPump::start(
            Arc::clone(&session),
            Arc::clone(&platform) as Arc<dyn HostPlatform>,
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(true)),
            Arc::clone(&coord),
            unfrozen_tx,
            coord.epoch(),
        );

        // 1. Initial frame arrives promptly.
        let first = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("first lock still timeout")
            .expect("first lock still");
        assert!(matches!(
            first,
            ReceivedMedia::Still { header, payload }
                if header.format == StillFormat::Jpeg
                    && payload.as_ref() == b"\xFF\xD8static-lock-screen\xFF\xD9"
        ));

        // 2. Static lock screen over 600ms (~3-4 poll cycles): ZERO duplicate frames emitted!
        let dup = tokio::time::timeout(Duration::from_millis(600), client.recv_media()).await;
        assert!(
            dup.is_err(),
            "static lock screen must NOT emit duplicate frames (got {dup:?})"
        );
        assert!(
            platform.gdi_lock_captures.load(Ordering::SeqCst) >= 2,
            "pump must still be polling for changes"
        );

        // 3. Explicit force_refresh() (e.g. RequestKeyframe / resume from background while locked)
        //    emits 1 fresh identical frame promptly and then resumes static suppression!
        let refresh_start = Instant::now();
        pump.force_refresh();
        let refreshed = tokio::time::timeout(Duration::from_millis(500), client.recv_media())
            .await
            .expect("force_refresh lock still timeout")
            .expect("force_refresh lock still");
        assert!(matches!(
            refreshed,
            ReceivedMedia::Still { header, payload }
                if header.format == StillFormat::Jpeg
                    && payload.as_ref() == b"\xFF\xD8static-lock-screen\xFF\xD9"
        ));
        assert!(
            refresh_start.elapsed() < Duration::from_millis(300),
            "force_refresh must wake Condvar promptly (took {:?})",
            refresh_start.elapsed()
        );
        let dup_after_refresh =
            tokio::time::timeout(Duration::from_millis(500), client.recv_media()).await;
        assert!(
            dup_after_refresh.is_err(),
            "static suppression must resume after force_refresh (got {dup_after_refresh:?})"
        );

        // 4. Mutate pixels (e.g. user pressed Space / clicked UAC Yes) + notify_input(): emits promptly!
        *platform.lock_screen_payload_override.lock().unwrap() = Some((
            StillFormat::Jpeg,
            Bytes::from_static(b"\xFF\xD8updated-pin-bullet\xFF\xD9"),
        ));
        let wake_start = Instant::now();
        pump.notify_input();
        let second = tokio::time::timeout(Duration::from_millis(500), client.recv_media())
            .await
            .expect("changed lock still timeout")
            .expect("changed lock still");
        assert!(matches!(
            second,
            ReceivedMedia::Still { header, payload }
                if header.format == StillFormat::Jpeg
                    && payload.as_ref() == b"\xFF\xD8updated-pin-bullet\xFF\xD9"
        ));
        assert!(
            wake_start.elapsed() < Duration::from_millis(250),
            "notify_input must wake idle pump promptly on pixel change (took {:?})",
            wake_start.elapsed()
        );

        let stop_start = Instant::now();
        pump.stop_async().await;
        assert!(
            stop_start.elapsed() < Duration::from_millis(150),
            "LockGdiPump::stop_async must wake via Condvar promptly (took {:?})",
            stop_start.elapsed()
        );
        server.close();
    }

    #[test]
    fn auto_dismiss_lock_app_gate_triggers_only_when_locked_on_default_with_system_privilege() {
        let locked_default = LockStateSnapshot {
            locked: true,
            state: DesktopState::Locked,
            desktop_name: "Default".into(),
            service_unlock_available: true,
            ..LockStateSnapshot::default()
        };
        assert!(should_auto_dismiss_lock_app_for_snapshot(
            &locked_default,
            true
        ));
        assert!(
            !should_auto_dismiss_lock_app_for_snapshot(&locked_default, false),
            "unprivileged user mode must never auto-dismiss"
        );

        let locked_winlogon = LockStateSnapshot {
            locked: true,
            state: DesktopState::Locked,
            desktop_name: "Winlogon".into(),
            service_unlock_available: true,
            ..LockStateSnapshot::default()
        };
        assert!(!should_auto_dismiss_lock_app_for_snapshot(
            &locked_winlogon,
            true
        ));

        let unlocked_default = LockStateSnapshot::default();
        assert!(!should_auto_dismiss_lock_app_for_snapshot(
            &unlocked_default,
            true
        ));
    }

    #[tokio::test]
    async fn unlocked_desktop_emits_zero_idle_stills_while_snapshot_and_winlogon_stills_remain_intact()
     {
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
                client_name: "MacBook Pro Retina".into(),
                width: 2880,
                height: 1800,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        for _ in 0..4 {
            let _ = client.recv_control().await.unwrap();
        }
        let first_media = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(first_media, ReceivedMedia::Video { .. }));

        // 1. Desktop SDR ClientCapabilities + pause/resume MUST emit ZERO unlocked StillFrame PNGs.
        client
            .send_control(&ControlMessage::ClientCapabilities {
                max_refresh_hz: 120,
                form_factor: "desktop".into(),
                display_placement: "right".into(),
                supports_hevc_10bit: false,
                supports_hevc_444: false,
                supports_client_cursor: true,
                supports_stylus: false,
                supports_client_mic: false,
                color_primaries: None,
                color_transfer: None,
            })
            .await
            .unwrap();
        let unlocked_still =
            tokio::time::timeout(Duration::from_millis(160), client.recv_media()).await;
        assert!(
            !matches!(unlocked_still, Ok(Ok(ReceivedMedia::Still { .. }))),
            "unlocked desktop session must NEVER emit idle StillFrame PNGs"
        );

        // 2. On-demand Agent SnapshotRequest STILL emits StillFrame cleanly!
        client
            .send_control(&ControlMessage::SnapshotRequest {
                request_id: 77,
                display_id: None,
                window_id: None,
                max_width: 1280,
                format: StillFormat::Png,
            })
            .await
            .unwrap();
        let snap_media = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("snapshot still timeout")
            .expect("snapshot still frame");
        match snap_media {
            ReceivedMedia::Still { header, .. } => {
                assert_eq!(header.gop_id, vela_protocol::SNAPSHOT_GOP_ID);
                assert_eq!(header.frame_id, 77);
            }
            other => panic!("expected SnapshotRequest StillFrame, got {other:?}"),
        }

        // 3. Winlogon lock-screen transition STILL emits lock-screen StillFrame cleanly!
        let lock_tx = platform
            .lock_tx
            .lock()
            .unwrap()
            .clone()
            .expect("lock_tx registered");
        let _ = lock_tx
            .send(LockStateSnapshot {
                state: crate::lock_screen::DesktopState::Locked,
                locked: true,
                secure_desktop: true,
                desktop_name: "Winlogon".into(),
                service_unlock_available: true,
                suggested_username: "Administrator".into(),
            })
            .await;

        let mut saw_lock_still = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !saw_lock_still && Instant::now() < deadline {
            if let Ok(Ok(ReceivedMedia::Still { header, .. })) =
                tokio::time::timeout(Duration::from_millis(300), client.recv_media()).await
                && header.gop_id != vela_protocol::SNAPSHOT_GOP_ID
            {
                saw_lock_still = true;
            }
        }
        assert!(
            saw_lock_still,
            "Winlogon lock-screen GDI StillFrame pump must remain 100% intact"
        );

        client.close();
        let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
        server.close();
    }

    #[tokio::test]
    async fn wave1b_binary_asset_offload_and_legacy_stream0_fallback() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let platform = Arc::new(MockPlatform::new());
        let (status_tx, _status_rx) = watch::channel(SessionStatusSnapshot::default());
        let plat_bg = Arc::clone(&platform);
        let srv_task = tokio::spawn(async move {
            let sess = Arc::new(server.accept().await.unwrap());
            let _ = handle_session(sess, plat_bg, status_tx).await;
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Wave1BClient".into(),
                width: 1920,
                height: 1080,
                scale: 1,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        for _ in 0..4 {
            let _ = client.recv_control().await.unwrap();
        }

        // Phase 1 (legacy peer): before MEDIA_CAP_BINARY_ASSET_OFFLOAD_V1, window & display
        // thumbnails stay on Stream 0.
        client
            .send_control(&ControlMessage::WindowThumbnailsRequest {
                max_width: 320,
                max_height: 180,
            })
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::WindowThumbnailsResponse { thumbnails } if thumbnails.len() == 1
        ));

        client
            .send_control(&ControlMessage::DisplayThumbnailsRequest {
                max_width: 320,
                max_height: 180,
            })
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::DisplayThumbnailsResponse { thumbnails } if !thumbnails.is_empty()
        ));

        // Phase 2: negotiate ProtocolExtensionCapabilities v5 and verify host advertises
        // MediaCapabilitiesV2 with HOST_MEDIA_CAPABILITIES_V2_FLAGS (0x07).
        client
            .send_control(&ControlMessage::ProtocolExtensionCapabilities {
                version: PROTOCOL_EXTENSION_VERSION_V5,
                supports_desktop_state_v2: false,
                supports_display_geometry_v2: false,
            })
            .await
            .unwrap();
        let mut saw_media_flags = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !saw_media_flags && Instant::now() < deadline {
            if let ControlMessage::MediaCapabilitiesV2 { media_flags, .. } =
                tokio::time::timeout(Duration::from_millis(500), client.recv_control())
                    .await
                    .unwrap()
                    .unwrap()
                && media_flags == HOST_MEDIA_CAPABILITIES_V2_FLAGS
            {
                saw_media_flags = true;
            }
        }
        assert!(
            saw_media_flags,
            "host must advertise all Wave 1B media_flags (0x07) in MediaCapabilitiesV2"
        );

        // Client enables MEDIA_CAP_BINARY_ASSET_OFFLOAD_V1.
        client
            .send_control(&ControlMessage::MediaCapabilitiesV2 {
                supports_unlocked_still_overlay: Some(false),
                color_range: None,
                media_flags: HOST_MEDIA_CAPABILITIES_V2_FLAGS,
            })
            .await
            .unwrap();

        // Phase 3: AppIcons, WindowThumbnails, and DisplayThumbnails now offload to BinaryAsset (0x07)
        // with raw binary bytes and ZERO Stream 0 bulk responses!
        client
            .send_control(&ControlMessage::WindowListRequest)
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::WindowListResponse { windows } if windows.len() == 1
        ));
        let (icon_hdr, icon_payload) =
            tokio::time::timeout(Duration::from_secs(2), client.recv_binary_asset())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(icon_hdr.asset_kind, AssetKind::AppIcon);
        assert_eq!(icon_hdr.flags, 0);
        assert!(icon_payload.ends_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]));

        client
            .send_control(&ControlMessage::WindowThumbnailsRequest {
                max_width: 320,
                max_height: 180,
            })
            .await
            .unwrap();
        let (wthumb_hdr, wthumb_payload) =
            tokio::time::timeout(Duration::from_secs(2), client.recv_binary_asset())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(wthumb_hdr.asset_kind, AssetKind::WindowThumbnail);
        assert_eq!(wthumb_hdr.asset_id, 101);
        assert_eq!(wthumb_hdr.flags, 0);
        assert!(wthumb_payload.ends_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]));

        client
            .send_control(&ControlMessage::DisplayThumbnailsRequest {
                max_width: 320,
                max_height: 180,
            })
            .await
            .unwrap();
        let (dthumb_hdr, dthumb_payload) =
            tokio::time::timeout(Duration::from_secs(2), client.recv_binary_asset())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(dthumb_hdr.asset_kind, AssetKind::WindowThumbnail);
        assert_eq!(dthumb_hdr.flags, BINARY_ASSET_FLAG_DISPLAY_THUMBNAIL);
        assert!(dthumb_payload.len() > 12);

        // Verify ZERO Stream 0 bulk responses leaked while offloading.
        client
            .send_control(&ControlMessage::Ping { ts_us: 77 })
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), client.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::Pong { ts_us: 77, .. }
        ));

        // Bidirectional client -> host ClipboardImage over BinaryAsset (0x07).
        let raw_clip = b"\x89PNG\r\n\x1a\nclip-bytes";
        let (clip_id, clip_payload) =
            encode_clipboard_image_binary_asset("image/png", "clip-hash-1", raw_clip).unwrap();
        client
            .send_binary_asset(
                AssetFrameHeader {
                    asset_kind: AssetKind::ClipboardImage,
                    asset_id: clip_id,
                    flags: 0,
                    payload_len: clip_payload.len() as u32,
                },
                clip_payload,
            )
            .await
            .unwrap();
        let clip_deadline = Instant::now() + Duration::from_secs(2);
        while platform.clip_images.lock().unwrap().is_empty() && Instant::now() < clip_deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let received_clips = platform.clip_images.lock().unwrap().clone();
        assert_eq!(received_clips.len(), 1);
        assert_eq!(received_clips[0].0, "image/png");
        assert_eq!(received_clips[0].1.as_slice(), raw_clip);

        // Also verify outbound helper sends BinaryAsset when peer_media_flags is set on client.
        client.set_peer_media_flags(HOST_MEDIA_CAPABILITIES_V2_FLAGS);
        let client_arc = Arc::new(client);
        send_clipboard_image_or_offload(&client_arc, "image/webp", b"RIFFWEBP", "clip-hash-2")
            .await
            .unwrap();
        let clip_deadline2 = Instant::now() + Duration::from_secs(2);
        while platform.clip_images.lock().unwrap().len() < 2 && Instant::now() < clip_deadline2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let received_clips2 = platform.clip_images.lock().unwrap().clone();
        assert_eq!(received_clips2.len(), 2);
        assert_eq!(received_clips2[1].0, "image/webp");
        assert_eq!(received_clips2[1].1.as_slice(), b"RIFFWEBP");

        client_arc
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
    }

    #[test]
    fn exam_rc7_video_pump_congestion_keyframe_dedup_suppresses_idr_storm() {
        // Reproduces sustained transport congestion where `send_video_frame(...) -> Ok(true)`
        // fires on every frame: `video_pump` MUST throttle congestion-triggered IDR requests to
        // `max(1500ms, 2 * rtt)` instead of requesting back-to-back IDRs on every frame.
        assert_eq!(
            compute_congestion_keyframe_cooldown(Duration::from_millis(2)),
            Duration::from_millis(1_500)
        );
        assert_eq!(
            compute_congestion_keyframe_cooldown(Duration::from_millis(750)),
            Duration::from_millis(1_500)
        );
        assert_eq!(
            compute_congestion_keyframe_cooldown(Duration::from_millis(900)),
            Duration::from_millis(1_800)
        );

        let mut dedup = KeyframeRequestDedup::new();
        let t0 = Instant::now();
        let lan_rtt = Duration::from_millis(2);

        // First congestion signal triggers one recovery IDR.
        assert!(dedup.should_accept_congestion(t0, lan_rtt));

        // 90 consecutive congested frames over 1,488ms MUST ALL be suppressed (zero IDR storm!).
        let mut accepted_during_burst = 0u32;
        for frame_idx in 1..=90u64 {
            let now = t0 + Duration::from_millis(frame_idx * 16);
            if dedup.should_accept_congestion(now, lan_rtt) {
                accepted_during_burst += 1;
            }
        }
        assert_eq!(
            accepted_during_burst, 0,
            "sustained congestion within 1.5s cooldown must suppress back-to-back IDR storm"
        );
        assert!(!dedup.should_accept_congestion(t0 + Duration::from_millis(1_499), lan_rtt));

        // Once the >= 1.5s cooldown expires, recovery IDR is accepted cleanly.
        let t1 = t0 + Duration::from_millis(1_500);
        assert!(dedup.should_accept_congestion(t1, lan_rtt));

        // High-RTT path (900ms -> 2 * RTT = 1800ms > 1500ms): honors 2 * RTT floor cleanly.
        let high_rtt = Duration::from_millis(900);
        assert!(!dedup.should_accept_congestion(t1 + Duration::from_millis(1_500), high_rtt));
        assert!(!dedup.should_accept_congestion(t1 + Duration::from_millis(1_799), high_rtt));
        assert!(dedup.should_accept_congestion(t1 + Duration::from_millis(1_800), high_rtt));
    }

    #[test]
    fn non_hdr_client_never_selects_hdr10_pq_and_keeps_fp16_tonemap_capture_on_hdr_desktop() {
        use crate::capture::gpu_yuv::{CaptureColorProfile, wants_fp16_surface_capture};

        // 1. Client color_transfer PQ parser (case-insensitive).
        assert!(client_color_transfer_supports_hdr_pq(Some("pq")));
        assert!(client_color_transfer_supports_hdr_pq(Some("PQ")));
        assert!(client_color_transfer_supports_hdr_pq(Some("st2084")));
        assert!(client_color_transfer_supports_hdr_pq(Some("SMPTE2084")));
        assert!(!client_color_transfer_supports_hdr_pq(Some("sdr")));
        assert!(!client_color_transfer_supports_hdr_pq(Some("bt709")));
        assert!(!client_color_transfer_supports_hdr_pq(Some("hlg")));
        assert!(!client_color_transfer_supports_hdr_pq(None));

        // 2. Non-HDR client (even with 10-bit HEVC!) on an active HDR desktop MUST resolve to
        //    Sdr8Bit420Bt709 + DisplayChanged(bt709, sdr) while keeping wants_fp16_surface_capture=true!
        for req in [VideoColorMode::Auto, VideoColorMode::Hdr10Bit420] {
            let eff = effective_video_color_mode(req, Some(true), false, true);
            assert_eq!(eff, VideoColorMode::Sdr8Bit420);
            let prof = resolve_capture_color_profile(VideoCodec::Hevc, eff, true);
            assert_eq!(prof, CaptureColorProfile::Sdr8Bit420Bt709);
            assert!(!prof.is_hdr_pq());
            assert!(
                wants_fp16_surface_capture(VideoCodec::Hevc, eff, true),
                "FP16 scRGB capture must stay enabled on HDR desktop for GPU tone mapping"
            );
            assert_eq!(
                display_color_metadata_for_profile(prof),
                (Some("bt709".to_string()), Some("sdr".to_string()))
            );
        }

        // 3. Genuine HDR10 PQ client (supports_hevc_10bit=true && client_supports_hdr_pq=true)
        //    on HDR desktop gets Hdr10Bit420PqBt2020 + DisplayChanged(bt2020, pq).
        let eff_hdr = effective_video_color_mode(VideoColorMode::Auto, Some(true), true, true);
        let prof_hdr = resolve_capture_color_profile(VideoCodec::Hevc, eff_hdr, true);
        assert_eq!(prof_hdr, CaptureColorProfile::Hdr10Bit420PqBt2020);
        // 4. Virtual Display Auto-HDR eligibility strictly requires HEVC + 10-bit capable + PQ
        //    + Auto/Hdr10Bit420 (never H.264, non-10-bit, Sdr8Bit420, or Chroma444).
        assert!(session_eligible_for_virtual_display_hdr(
            VideoCodec::Hevc,
            Some(true),
            true,
            VideoColorMode::Auto,
        ));
        assert!(session_eligible_for_virtual_display_hdr(
            VideoCodec::Hevc,
            None,
            true,
            VideoColorMode::Hdr10Bit420,
        ));
        assert!(!session_eligible_for_virtual_display_hdr(
            VideoCodec::H264,
            Some(true),
            true,
            VideoColorMode::Auto,
        ));
        assert!(!session_eligible_for_virtual_display_hdr(
            VideoCodec::Hevc,
            Some(false),
            true,
            VideoColorMode::Auto,
        ));
        assert!(!session_eligible_for_virtual_display_hdr(
            VideoCodec::Hevc,
            Some(true),
            true,
            VideoColorMode::Sdr8Bit420,
        ));
        assert!(!session_eligible_for_virtual_display_hdr(
            VideoCodec::Hevc,
            Some(true),
            true,
            VideoColorMode::Chroma444,
        ));

        // 5. ActiveCaptureSignature includes CaptureColorProfile so Hdr10Bit420 transitions
        //    between Sdr10Bit420Bt709 and Hdr10Bit420PqBt2020 NEVER skip capture restart!
        let sample_req = VideoSessionRequest {
            width: 2560,
            height: 1600,
            fps: 60,
            bitrate_kbps: 20_000,
            codec: VideoCodec::Hevc,
            hide_cursor: false,
            color_mode: VideoColorMode::Hdr10Bit420,
            target_device_name: Some(r"\\.\DISPLAY6".into()),
        };
        assert_ne!(
            ActiveCaptureSignature::from_request(
                &sample_req,
                CaptureColorProfile::Sdr10Bit420Bt709
            ),
            ActiveCaptureSignature::from_request(
                &sample_req,
                CaptureColorProfile::Hdr10Bit420PqBt2020
            )
        );
    }

    #[tokio::test]
    async fn session_restarts_capture_on_hdr10bit420_vdd_auto_hdr_upgrade_and_downgrade() {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let platform = Arc::new(MockPlatform::new());
        platform.vdd_hdr_supported.store(true, Ordering::SeqCst);
        platform
            .active_display_is_hdr
            .store(false, Ordering::SeqCst);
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
                client_name: "Hdr10Bit420SwitchClient".into(),
                width: 2560,
                height: 1600,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        for _ in 0..4 {
            let _ = client.recv_control().await.unwrap();
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();

        // Select explicit 10bit_420 while client is still SDR -> resolves Sdr10Bit420Bt709.
        client
            .send_control(&ControlMessage::VideoQualityControl {
                color_mode: "10bit_420".into(),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged {
                color_primaries: Some(ref p),
                color_transfer: Some(ref t),
                ..
            } if p == "bt709" && t == "sdr"
        ));
        let count_after_sdr_10bit = platform.video_requests.lock().unwrap().len();

        // Upgrade client to HDR10 PQ -> enables VDD Auto-HDR AND MUST restart capture into PQ!
        client
            .send_control(&ControlMessage::ClientCapabilities {
                max_refresh_hz: 60,
                form_factor: "desktop".into(),
                display_placement: "right".into(),
                supports_hevc_10bit: true,
                supports_hevc_444: false,
                supports_client_cursor: true,
                supports_stylus: false,
                supports_client_mic: false,
                color_primaries: Some("bt2020".into()),
                color_transfer: Some("pq".into()),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged {
                color_primaries: Some(ref p),
                color_transfer: Some(ref t),
                ..
            } if p == "bt2020" && t == "pq"
        ));
        assert!(platform.active_display_is_hdr.load(Ordering::SeqCst));
        let count_after_hdr_upgrade = platform.video_requests.lock().unwrap().len();
        assert!(
            count_after_hdr_upgrade > count_after_sdr_10bit,
            "SDR->HDR transition on Hdr10Bit420 must restart capture (before={count_after_sdr_10bit}, after={count_after_hdr_upgrade})"
        );

        // Downgrade client back to SDR -> restores VDD HDR=false AND MUST restart capture into SDR!
        client
            .send_control(&ControlMessage::ClientCapabilities {
                max_refresh_hz: 60,
                form_factor: "desktop".into(),
                display_placement: "right".into(),
                supports_hevc_10bit: true,
                supports_hevc_444: false,
                supports_client_cursor: true,
                supports_stylus: false,
                supports_client_mic: false,
                color_primaries: Some("display_p3".into()),
                color_transfer: Some("srgb".into()),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged {
                color_primaries: Some(ref p),
                color_transfer: Some(ref t),
                ..
            } if p == "bt709" && t == "sdr"
        ));
        assert!(!platform.active_display_is_hdr.load(Ordering::SeqCst));
        let count_after_sdr_downgrade = platform.video_requests.lock().unwrap().len();
        assert!(
            count_after_sdr_downgrade > count_after_hdr_upgrade,
            "HDR->SDR transition on Hdr10Bit420 must restart capture to avoid PQ/SEI leak (before={count_after_hdr_upgrade}, after={count_after_sdr_downgrade})"
        );

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
    }

    #[tokio::test]
    async fn session_negotiates_hdr_tonemap_for_sdr_clients_and_auto_hdr_for_pq_clients() {
        // Part A: SDR client with 10-bit HEVC on an HDR desktop stays in SDR BT.709 tone mapping.
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let platform = Arc::new(MockPlatform::new());
        platform.active_display_is_hdr.store(true, Ordering::SeqCst);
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
                client_name: "NonHdr10BitClient".into(),
                width: 2560,
                height: 1600,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        for _ in 0..4 {
            let _ = client.recv_control().await.unwrap();
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();

        // Client advertises 10-bit HEVC, but color_transfer = "sdr" (NOT PQ!).
        client
            .send_control(&ControlMessage::ClientCapabilities {
                max_refresh_hz: 60,
                form_factor: "tablet".into(),
                display_placement: "corner".into(),
                supports_hevc_10bit: true,
                supports_hevc_444: false,
                supports_client_cursor: false,
                supports_stylus: false,
                supports_client_mic: false,
                color_primaries: Some("bt709".into()),
                color_transfer: Some("sdr".into()),
            })
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 111 })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::Pong { ts_us: 111, .. }
        ));
        {
            let reqs = platform.video_requests.lock().unwrap();
            assert_eq!(reqs.last().unwrap().color_mode, VideoColorMode::Sdr8Bit420);
        }

        // Now upgrade to an HDR10 PQ client (color_transfer = "ST2084") on the same HDR desktop ->
        // emits DisplayChanged(bt2020, pq)!
        client
            .send_control(&ControlMessage::ClientCapabilities {
                max_refresh_hz: 60,
                form_factor: "tablet".into(),
                display_placement: "corner".into(),
                supports_hevc_10bit: true,
                supports_hevc_444: false,
                supports_client_cursor: false,
                supports_stylus: false,
                supports_client_mic: false,
                color_primaries: Some("bt2020".into()),
                color_transfer: Some("ST2084".into()),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged {
                color_primaries: Some(ref p),
                color_transfer: Some(ref t),
                ..
            } if p == "bt2020" && t == "pq"
        ));
        let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap();

        // Part B: Enable Auto-HDR support on the virtual display; switching to sdr_420 restores
        // virtual display HDR back to false and emits DisplayChanged(bt709, sdr)!
        platform.vdd_hdr_supported.store(true, Ordering::SeqCst);
        client
            .send_control(&ControlMessage::VideoQualityControl {
                color_mode: "sdr_420".into(),
            })
            .await
            .unwrap();
        assert!(matches!(
            client.recv_control().await.unwrap(),
            ControlMessage::DisplayChanged {
                color_primaries: Some(ref p),
                color_transfer: Some(ref t),
                ..
            } if p == "bt709" && t == "sdr"
        ));
        assert!(
            !platform.active_display_is_hdr.load(Ordering::SeqCst),
            "switching to sdr_420 must restore virtual display HDR back to off"
        );

        client
            .send_control(&ControlMessage::Disconnect)
            .await
            .unwrap();
        srv_task.await.unwrap();
        server.close();
    }
}
