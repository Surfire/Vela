//! Windows.Graphics.Capture (WGC) / DXGI Desktop Duplication + 3-slot D3D11 GPU VideoProcessor
//! (SDR BT.709 NV12 & true 10-bit HDR10 PQ BT.2020 P010 via `R16G16B16A16_FLOAT`) + Media
//! Foundation hardware H.264/HEVC capture pipeline, off-thread 250ms lossless PNG still overlays,
//! high-resolution 120Hz waitable-timer pacing, and GDI fallback for `WinSta0\Winlogon`.

pub mod gpu_yuv;
pub mod mf_encoder;
pub mod sources;
pub mod still_worker;

pub use still_worker as still_frame;

pub use gpu_yuv::{
    CaptureColorProfile, VideoProcessorColorPlan, YUV_RING_SLOTS, bgra_to_nv12_bt709_full,
    bgra_to_nv12_bt709_studio, plan_video_processor_colors, resolve_capture_color_profile,
    wants_fp16_surface_capture, wants_p010_hevc,
};
pub use mf_encoder::{
    MfVuiDescriptor, apply_video_color_flags, compute_mf_gop_frames, is_annexb_keyframe,
    make_video_header, vui_descriptor_for_profile,
};
pub use sources::{
    DXGI_ACQUIRE_INITIAL_WAIT_MS, DXGI_ACQUIRE_STEADY_WAIT_MS,
    DXGI_STATIC_BOOTSTRAP_TIMEOUT_THRESHOLD, dxgi_acquire_wait_ms,
    dxgi_should_bootstrap_initial_frame, dxgi_should_process_frame,
    resolve_target_monitor_from_list,
};
pub use still_worker::{
    EncodedStillFrame, StillEncodeJob, StillFrameDebouncer, StillFrameWorker, encode_bgra_to_png,
};

use anyhow::Result;
use bytes::Bytes;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use vela_protocol::{VideoCodec, VideoFrameHeader};

/// Requested video color depth & chroma subsampling mode (wire-compatible with macOS Vela).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VideoColorMode {
    #[default]
    Auto,
    Sdr8Bit420,
    Hdr10Bit420,
    Chroma444,
}

impl VideoColorMode {
    /// Parses the wire `VideoQualityControl.color_mode` string into a [`VideoColorMode`].
    pub fn from_wire(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Self::Auto,
            "10bit_420" | "10bit" | "hdr10" | "p010" => Self::Hdr10Bit420,
            "444" | "chroma444" | "4:4:4" => Self::Chroma444,
            _ => Self::Sdr8Bit420,
        }
    }

    /// Returns the canonical wire representation matching macOS `VelaVideoColorMode`.
    pub fn as_wire(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Sdr8Bit420 => "8bit_420",
            Self::Hdr10Bit420 => "10bit_420",
            Self::Chroma444 => "444",
        }
    }
}

/// Outcome of non-blocking bounded-queue video submission from the capture thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureEnqueueOutcome {
    /// Frame was accepted into the bounded channel.
    Sent,
    /// Disposable non-reference frame was dropped cleanly under backpressure (GOP intact).
    DroppedDisposable,
    /// Reference frame (IDR or reference P-frame) could not be enqueued under sustained
    /// backpressure; caller MUST force a fresh IDR GOP on the next frame instead of silently
    /// continuing a broken reference chain.
    DroppedReferenceNeedsIdr,
    /// Capture should yield immediately because `control` was paused or stopped while waiting.
    InterruptedByControl,
    /// Receiver closed (session ended); capture loop MUST exit.
    ChannelClosed,
}

/// Attempts to enqueue `frame` onto `video_tx` without ever stalling the capture thread indefinitely:
/// - Immediately delivers when capacity is available.
/// - Drops disposable non-reference frames immediately when full (preserving GOP continuity).
/// - For reference frames when full, waits in short 2ms interruptible slices up to `max_ref_wait`
///   checking `control.is_stopped()` / `control.is_paused()`; if still full, drops and returns
///   `DroppedReferenceNeedsIdr` so the encoder starts a clean new GOP instead of hanging or
///   silently breaking P-frame references.
pub fn try_enqueue_capture_frame(
    video_tx: &tokio::sync::mpsc::Sender<EncodedVideoFrame>,
    control: &CaptureControl,
    mut frame: EncodedVideoFrame,
    max_ref_wait: std::time::Duration,
) -> CaptureEnqueueOutcome {
    let is_disposable = frame.header.is_disposable();
    let deadline = std::time::Instant::now() + max_ref_wait;
    loop {
        match video_tx.try_send(frame) {
            Ok(()) => return CaptureEnqueueOutcome::Sent,
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                return CaptureEnqueueOutcome::ChannelClosed;
            }
            Err(tokio::sync::mpsc::error::TrySendError::Full(returned)) => {
                if is_disposable {
                    return CaptureEnqueueOutcome::DroppedDisposable;
                }
                if control.is_stopped() || control.is_paused() {
                    return CaptureEnqueueOutcome::InterruptedByControl;
                }
                let now = std::time::Instant::now();
                if now >= deadline {
                    return CaptureEnqueueOutcome::DroppedReferenceNeedsIdr;
                }
                frame = returned;
                let slice = (deadline - now).min(std::time::Duration::from_millis(2));
                std::thread::sleep(slice);
            }
        }
    }
}

/// Computes the deterministic next wait slice toward `next_deadline`, advancing `next_deadline`
/// cleanly without cumulative drift at 120Hz (`8.33ms` budget) while capping each wait to `8ms`
/// so stop/keyframe signals remain responsive.
pub fn compute_next_frame_wait(
    now: std::time::Instant,
    next_deadline: &mut std::time::Instant,
    frame_budget: std::time::Duration,
) -> Option<std::time::Duration> {
    if now >= *next_deadline {
        let next = *next_deadline + frame_budget;
        *next_deadline = if next > now { next } else { now + frame_budget };
        return None;
    }
    let remain = *next_deadline - now;
    Some(remain.min(std::time::Duration::from_millis(8)))
}

/// Resolves the true capture/submission anchor instant for frame pacing.
///
/// When `frame_acquired_at_hint` is `Some(submitted_at)` (populated by pipelined Async MFT
/// encoders from the exact capture/submission instant), returns `submitted_at` directly (clamped
/// `<= emit_done`) WITHOUT clamping forward to `tick_now`: a frame submitted on tick N and
/// drained on tick N+1 (`NoFrame`) genuinely has `submitted_at < tick_now`, so clamping forward
/// to `tick_now` would push `next_frame_deadline` past the next VSync and cause 60fps phase
/// drift. When `None`, falls back to `(emit_done - encode_us).max(tick_now)`.
pub(crate) fn resolve_frame_pacing_anchor(
    tick_now: std::time::Instant,
    emit_done: std::time::Instant,
    encode_us: u64,
    frame_acquired_at_hint: Option<std::time::Instant>,
) -> std::time::Instant {
    if let Some(submitted_at) = frame_acquired_at_hint {
        submitted_at.min(emit_done)
    } else {
        emit_done
            .checked_sub(std::time::Duration::from_micros(encode_us))
            .unwrap_or(emit_done)
            .max(tick_now)
    }
}

/// Advances the frame pacing deadline after a frame acquired at `frame_acquired_at` has been
/// encoded and enqueued.
///
/// - When `waited_for_frame` is `false` (the capture source already had a frame ready, e.g. a
///   144Hz monitor capped to 60fps or catching up after a brief encode spike), advance strictly
///   by `next_deadline + frame_budget` (clamped to `frame_acquired_at + frame_budget` if more
///   than one full frame behind) to preserve exact drift-free `target_fps` cadence.
/// - When `waited_for_frame` is `true` (DXGI `AcquireNextFrame` blocked or timed out waiting
///   for a VSync/present edge, e.g. a 60Hz / 59.94Hz virtual display or a 60fps 3D game running
///   on a 120Hz VDD that occasionally slips +1 VSync to 25ms and catches up 8.33ms later),
///   advance by `72%` of `frame_budget` (`~12.0ms` at 60fps, `~6.0ms` at 120fps): strictly
///   longer than a 120Hz half-frame (`8.33ms`) so intermediate VSync edges are filtered, yet
///   leaving `~4.67ms` catch-up headroom so slipped 60fps frames never coalesce or double-sleep.
pub fn advance_deadline_after_frame_emit(
    next_deadline: std::time::Instant,
    frame_acquired_at: std::time::Instant,
    frame_budget: std::time::Duration,
    waited_for_frame: bool,
) -> std::time::Instant {
    if waited_for_frame {
        let phase_lock_delay = frame_budget
            .saturating_mul(72)
            .checked_div(100)
            .unwrap_or(frame_budget);
        return frame_acquired_at + phase_lock_delay;
    }
    let candidate = next_deadline + frame_budget;
    if candidate > frame_acquired_at {
        candidate
    } else {
        frame_acquired_at + frame_budget
    }
}

/// Reusable high-resolution frame pacer backed by Win32 `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`
/// on Windows (achieving sub-ms deterministic 8.33ms 120Hz pacing without OS 15.6ms tick jitter)
/// and `std::thread::sleep` on non-Windows.
pub struct HighResPacer {
    #[cfg(windows)]
    timer: Option<windows::Win32::Foundation::HANDLE>,
}

impl Default for HighResPacer {
    fn default() -> Self {
        Self::new()
    }
}

impl HighResPacer {
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            use windows::Win32::System::Threading::{
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, TIMER_ALL_ACCESS,
            };
            use windows::core::PCWSTR;
            let timer = unsafe {
                CreateWaitableTimerExW(
                    None,
                    PCWSTR::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS.0,
                )
                .or_else(|_| CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0))
            }
            .ok();
            Self { timer }
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }

    pub fn wait(&self, duration: std::time::Duration) {
        if duration.is_zero() {
            return;
        }
        #[cfg(windows)]
        {
            use windows::Win32::System::Threading::{
                INFINITE, SetWaitableTimer, WaitForSingleObject,
            };
            if let Some(handle) = self.timer {
                let ticks_100ns = -((duration.as_nanos() / 100).max(1) as i64);
                if unsafe { SetWaitableTimer(handle, &ticks_100ns, 0, None, None, false) }.is_ok() {
                    unsafe {
                        let _ = WaitForSingleObject(handle, INFINITE);
                    }
                    return;
                }
            }
        }
        std::thread::sleep(duration);
    }
}

#[cfg(windows)]
impl Drop for HighResPacer {
    fn drop(&mut self) {
        if let Some(handle) = self.timer.take()
            && !handle.is_invalid()
        {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(handle);
            }
        }
    }
}

/// Structured notification emitted by the capture loop when live display recovery rebinds to a
/// renumbered virtual display or falls back honestly to the primary physical display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureTargetEvent {
    /// The virtual display remained available under a newly enumerated Win32 device name.
    ReboundVirtual {
        device_name: String,
        width: u16,
        height: u16,
    },
    /// The requested virtual display became unavailable after bounded recovery retries; capture
    /// fell back cleanly to the host's physical display without terminating the session.
    FallbackPhysical {
        device_name: Option<String>,
        width: u16,
        height: u16,
        reason: String,
    },
}

/// Pacer queue delay threshold (`> 38ms` at 60+ fps) above which raw capture frames are skipped
/// BEFORE feeding Media Foundation encode (parity with macOS `CapturePipeline.swift`).
pub const PACER_BACKPRESSURE_SKIP_THRESHOLD_MS: u64 = 38;
/// Legacy maximum consecutive ingress skip window (`120ms`).
pub const PACER_BACKPRESSURE_MAX_SKIP_WINDOW: std::time::Duration =
    std::time::Duration::from_millis(120);
/// Floor for adaptive ingress skip window (`67ms` => `~15 fps` minimum cadence under sustained
/// pacer backlog instead of collapsing to `8.3 fps` at `120ms`).
pub const PACER_BACKPRESSURE_ADAPTIVE_MIN_SKIP_WINDOW_MS: u64 = 67;

/// Computes the FPS-adaptive pacer queue delay threshold:
/// - `60/120 fps`: `38ms` (`~2.25` frame budgets, matching high-FPS LAN/WAN responsiveness)
/// - `30 fps`: `75ms` (`2.25 * 33.3ms`, so a single normal 10–15 KB frame draining in `40–60ms`
///   at `2 Mbps` never triggers self-inflicted frame skipping)
pub fn pacer_backpressure_skip_threshold_ms(target_fps: u32) -> u64 {
    let fps = u64::from(target_fps.clamp(15, 120));
    (2_250 / fps).max(PACER_BACKPRESSURE_SKIP_THRESHOLD_MS)
}

/// Computes the FPS-adaptive maximum consecutive ingress skip window (`67ms` at `30..=120 fps`
/// so sustained WAN congestion holds `>= 15 fps` instead of collapsing to `8.1 fps`).
pub fn pacer_backpressure_max_skip_window(target_fps: u32) -> std::time::Duration {
    let fps = u64::from(target_fps.clamp(15, 120));
    let ms = (2_000 / fps).clamp(
        PACER_BACKPRESSURE_ADAPTIVE_MIN_SKIP_WINDOW_MS,
        PACER_BACKPRESSURE_MAX_SKIP_WINDOW.as_millis() as u64,
    );
    std::time::Duration::from_millis(ms)
}

/// Pure ingress backpressure predicate matching macOS `CapturePipeline.shouldSkipIngressForPacerBackpressure`:
/// skips raw capture/encode BEFORE feeding MFT whenever `pacer_delay_ms > 38`, `!force_idr`,
/// and `since_last_encoded < 120ms` (never skipping forced keyframes or starving updates past 120ms).
pub fn should_skip_capture_ingress_for_pacer(
    pacer_delay_ms: u64,
    force_idr: bool,
    since_last_encoded: std::time::Duration,
) -> bool {
    if force_idr || pacer_delay_ms <= PACER_BACKPRESSURE_SKIP_THRESHOLD_MS {
        return false;
    }
    since_last_encoded < PACER_BACKPRESSURE_MAX_SKIP_WINDOW
}

/// FPS-adaptive ingress backpressure predicate used by the live capture loop: scales the pacer
/// delay threshold (`38ms` @ 60fps, `75ms` @ 30fps) so normal single-frame pacing at 2 Mbps never
/// skips every other frame, and caps skip intervals at `67ms` (`>= 15 fps` floor).
pub fn should_skip_capture_ingress_for_pacer_for_fps(
    pacer_delay_ms: u64,
    force_idr: bool,
    since_last_encoded: std::time::Duration,
    target_fps: u32,
) -> bool {
    let threshold_ms = pacer_backpressure_skip_threshold_ms(target_fps);
    if force_idr || pacer_delay_ms <= threshold_ms {
        return false;
    }
    since_last_encoded < pacer_backpressure_max_skip_window(target_fps)
}

static SESSION_WAN_HINT: AtomicBool = AtomicBool::new(false);

/// Publishes the active session's WAN hint (`true` for non-LAN/non-USB paths) so newly started
/// capture pipelines adopt the 30s WAN GOP even when launched through `CaptureExtras::default()`.
pub fn set_session_wan_hint(is_wan: bool) {
    SESSION_WAN_HINT.store(is_wan, Ordering::Release);
}

/// Reads the active session's WAN hint (`true` for non-LAN/non-USB paths).
pub fn session_wan_hint() -> bool {
    SESSION_WAN_HINT.load(Ordering::Acquire)
}

/// Optional extended capture parameters (color profile & exact Windows display device targeting)
/// kept separate from [`CaptureConfig`] for backwards-compatible struct initialization.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CaptureExtras {
    pub color_mode: VideoColorMode,
    /// Exact Windows display device name (e.g. `r"\\.\DISPLAY2"`) to bind WGC/DXGI directly.
    pub target_device_name: Option<String>,
    /// Permits rebinding to a renumbered live virtual display if `target_device_name` vanished
    /// across a Windows PnP/IddCx reset after bounded retries.
    pub allow_virtual_rebind: bool,
    /// Permits falling back cleanly to the primary physical display after sustained virtual
    /// display unavailability instead of freezing capture forever.
    pub allow_physical_fallback: bool,
    /// Explicit WAN/non-LAN override for encoder GOP sizing (`None` inherits `CaptureControl` /
    /// session WAN hint).
    pub is_wan: Option<bool>,
}

/// Video capture & encoder configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureConfig {
    pub width: u16,
    pub height: u16,
    pub fps: u8,
    pub bitrate_kbps: u32,
    pub codec: VideoCodec,
    pub prefer_virtual_display: bool,
    pub hide_cursor: bool,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            width: 2560,
            height: 1600,
            fps: 60,
            bitrate_kbps: 20_000,
            codec: VideoCodec::Hevc,
            prefer_virtual_display: true,
            hide_cursor: false,
        }
    }
}

struct PacerDelayProvider(Arc<dyn Fn() -> u64 + Send + Sync>);

impl std::fmt::Debug for PacerDelayProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PacerDelayProvider(..)")
    }
}

/// Shared lock-free runtime control handle passed between `SessionController` and the capture loop.
#[derive(Debug)]
pub struct CaptureControl {
    stop: AtomicBool,
    paused: AtomicBool,
    target_fps: AtomicU32,
    target_bitrate_kbps: AtomicU32,
    force_keyframe_gen: AtomicU64,
    hide_cursor: AtomicBool,
    dropped_disposable: AtomicU64,
    dropped_reference: AtomicU64,
    queue_full_events: AtomicU64,
    measured_fps_x100: AtomicU32,
    pacer_queue_delay_ms: AtomicU64,
    pacer_queue_delay_provider: std::sync::OnceLock<PacerDelayProvider>,
    is_wan: AtomicBool,
    still_overlay_enabled: AtomicBool,
}

impl CaptureControl {
    pub fn new(initial_fps: u8, initial_bitrate_kbps: u32, hide_cursor: bool) -> Arc<Self> {
        Arc::new(Self {
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            target_fps: AtomicU32::new(u32::from(initial_fps.clamp(15, 120))),
            target_bitrate_kbps: AtomicU32::new(initial_bitrate_kbps.clamp(800, 50_000)),
            force_keyframe_gen: AtomicU64::new(1),
            hide_cursor: AtomicBool::new(hide_cursor),
            dropped_disposable: AtomicU64::new(0),
            dropped_reference: AtomicU64::new(0),
            queue_full_events: AtomicU64::new(0),
            measured_fps_x100: AtomicU32::new(0),
            pacer_queue_delay_ms: AtomicU64::new(0),
            pacer_queue_delay_provider: std::sync::OnceLock::new(),
            is_wan: AtomicBool::new(false),
            still_overlay_enabled: AtomicBool::new(false),
        })
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    pub fn stop_flag(&self) -> &AtomicBool {
        &self.stop
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn set_target_fps(&self, fps: u8) {
        self.target_fps
            .store(u32::from(fps.clamp(15, 120)), Ordering::Relaxed);
    }

    pub fn target_fps(&self) -> u32 {
        self.target_fps.load(Ordering::Relaxed).clamp(15, 120)
    }

    pub fn set_target_bitrate_kbps(&self, kbps: u32) {
        self.target_bitrate_kbps
            .store(kbps.clamp(800, 50_000), Ordering::Relaxed);
    }

    pub fn target_bitrate_kbps(&self) -> u32 {
        self.target_bitrate_kbps
            .load(Ordering::Relaxed)
            .clamp(800, 50_000)
    }

    pub fn request_keyframe(&self) {
        self.force_keyframe_gen.fetch_add(1, Ordering::AcqRel);
    }

    pub fn keyframe_generation(&self) -> u64 {
        self.force_keyframe_gen.load(Ordering::Acquire)
    }

    pub fn set_hide_cursor(&self, hide: bool) {
        self.hide_cursor.store(hide, Ordering::Relaxed);
    }

    pub fn hide_cursor(&self) -> bool {
        self.hide_cursor.load(Ordering::Relaxed)
    }

    pub fn record_dropped_disposable(&self) {
        self.dropped_disposable.fetch_add(1, Ordering::Relaxed);
        self.queue_full_events.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_dropped_reference(&self) {
        self.dropped_reference.fetch_add(1, Ordering::Relaxed);
        self.queue_full_events.fetch_add(1, Ordering::Relaxed);
    }

    pub fn take_drop_counters(&self) -> (u64, u64, u64) {
        (
            self.dropped_disposable.swap(0, Ordering::Relaxed),
            self.dropped_reference.swap(0, Ordering::Relaxed),
            self.queue_full_events.swap(0, Ordering::Relaxed),
        )
    }

    pub fn set_measured_fps(&self, fps: f64) {
        let centi = if fps.is_finite() && fps > 0.0 {
            (fps.clamp(0.0, 1000.0) * 100.0).round() as u32
        } else {
            0
        };
        self.measured_fps_x100.store(centi, Ordering::Relaxed);
    }

    pub fn measured_fps_x100(&self) -> u32 {
        self.measured_fps_x100.load(Ordering::Relaxed)
    }

    /// Updates the fallback atomic pacer queue delay in milliseconds (used when no live
    /// provider callback is attached, e.g. in unit tests).
    pub fn set_pacer_queue_delay_ms(&self, delay_ms: u64) {
        self.pacer_queue_delay_ms.store(delay_ms, Ordering::Relaxed);
    }

    /// Attaches a lock-free live provider reading `VelaSession::rtc_pacer_queue_delay_ms()`
    /// directly on every capture tick with zero mutex overhead.
    pub fn set_pacer_queue_delay_provider(&self, provider: Arc<dyn Fn() -> u64 + Send + Sync>) {
        let _ = self
            .pacer_queue_delay_provider
            .set(PacerDelayProvider(provider));
    }

    /// Reads the live RTC pacer queue delay in milliseconds (`0` when no backlog is present).
    pub fn pacer_queue_delay_ms(&self) -> u64 {
        if let Some(provider) = self.pacer_queue_delay_provider.get() {
            (provider.0)()
        } else {
            self.pacer_queue_delay_ms.load(Ordering::Relaxed)
        }
    }

    pub fn set_is_wan(&self, is_wan: bool) {
        self.is_wan.store(is_wan, Ordering::Relaxed);
    }

    pub fn is_wan(&self) -> bool {
        self.is_wan.load(Ordering::Relaxed)
    }

    /// Dynamically gates 250ms idle still-frame overlays on/off (lock-free).
    /// Enabled ONLY for interactive Desktop Viewers running SDR (non-HDR PQ) with live video
    /// unpaused; stays `false` for mobile (`phone`/`tablet`), `agent` CLI, and 10-bit HDR PQ.
    pub fn set_still_overlay_enabled(&self, enabled: bool) {
        self.still_overlay_enabled.store(enabled, Ordering::Release);
    }

    pub fn is_still_overlay_enabled(&self) -> bool {
        self.still_overlay_enabled.load(Ordering::Acquire)
    }
}

/// Returns `true` when `ClientCapabilities.form_factor` identifies a Desktop Viewer
/// (macOS / Windows / Linux) eligible for 250ms idle still-frame overlays.
pub fn is_desktop_form_factor(form_factor: &str) -> bool {
    let norm = form_factor.trim().to_ascii_lowercase();
    norm == "desktop"
        || norm.starts_with("desktop-")
        || matches!(norm.as_str(), "mac" | "macos" | "windows" | "linux")
}

/// Evaluates whether 250ms idle still-frame overlays should be enabled for the active session.
///
/// Strictly enabled ONLY for interactive Desktop Viewers in SDR mode (`!is_hdr`) with live video
/// unpaused (`!video_paused`). Mobile (`phone`/`tablet`), headless `agent` CLI, 10-bit HDR PQ,
/// paused video, and lock/secure desktops stay OFF with zero readback or wire overhead.
pub fn should_enable_still_overlay(
    form_factor: &str,
    is_hdr: bool,
    video_paused: bool,
    is_interactive: bool,
) -> bool {
    is_desktop_form_factor(form_factor) && !is_hdr && !video_paused && is_interactive
}

/// Runtime per-tick gate for automatic 250ms idle `StillFrame` (`0x04`) overlays inside the
/// interactive capture loop.
///
/// Suppresses automatic unpaced 4K idle stills whenever the active path is classified as WAN
/// (`is_wan == true`) or ABR target bitrate has dropped below
/// [`still_worker::STILL_WAN_BITRATE_THRESHOLD_KBPS`] (`15 Mbps`), preventing 300-400 KB unpaced
/// still bursts from blowing out shallow Tailscale/DERP/WAN queues on every mouse pause while
/// preserving crisp LAN (`>= 15 Mbps`) desktop stills and separate Winlogon/UAC `SecurePrompt` stills.
pub fn should_allow_idle_still_overlay(
    still_overlay_enabled: bool,
    is_hdr_pq: bool,
    is_wan: bool,
    target_bitrate_kbps: u32,
) -> bool {
    still_overlay_enabled
        && !is_hdr_pq
        && !is_wan
        && target_bitrate_kbps >= still_worker::STILL_WAN_BITRATE_THRESHOLD_KBPS
}

/// Maximum duration a Phase 2 `D3D11_MAP_FLAG_DO_NOT_WAIT` staging readback may stay `Pending`
/// before being cancelled so a wedged/stalled D3D11 UMD driver can never spin indefinitely.
pub const STILL_READBACK_POLL_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(200);

/// Maximum consecutive `StillReadbackPoll::Pending` polls (~50 × 4ms = ~200ms) before cancelling
/// an in-flight staging readback and marking that static frame skipped until new motion arrives.
pub const STILL_READBACK_MAX_PENDING_POLLS: u32 = 50;

/// Result of polling a non-blocking 2-phase GPU staging readback for an idle still frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StillReadbackPoll {
    /// Staging copy completed and pixels were written into `out_buf`:
    /// `(width, height, stride, max_long_edge)`.
    Ready(u32, u32, usize, u32),
    /// GPU copy is still in flight (`DXGI_ERROR_WAS_STILL_DRAWING`); caller returns with
    /// 0.0ms stall and retries on the next idle tick.
    Pending,
    /// No frame is currently available to read back.
    NotAvailable,
}

/// Runtime capability & fallback summary for diagnostics / headless CI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureBackendStatus {
    pub wgc_available: bool,
    pub mf_hardware_encoder: bool,
    pub active_codec: VideoCodec,
    pub fallback_reason: Option<String>,
}

/// Encoded video access unit ready for `VelaSession::send_video_frame`, carrying observed
/// capture+encode latency (`encode_us`) for opt-in Glass-to-Glass telemetry and an optional
/// capture/submission timestamp (`acquired_at`) so pipelined Async MFT drains anchor pacing
/// to the true capture instant rather than the late drain tick.
#[derive(Clone, Debug)]
pub struct EncodedVideoFrame {
    pub header: VideoFrameHeader,
    pub payload: Bytes,
    pub encode_us: u64,
    pub acquired_at: Option<std::time::Instant>,
}

/// Computes aspect-preserving even encode dimensions from the physical/virtual monitor size and
/// the client's requested viewport dimensions.
pub fn compute_encode_dimensions(
    monitor_w: u16,
    monitor_h: u16,
    client_req_w: u16,
    client_req_h: u16,
) -> (u16, u16) {
    let mw = u32::from(monitor_w.max(2)) & !1;
    let mh = u32::from(monitor_h.max(2)) & !1;
    let cap_long = if client_req_w == 0 && client_req_h == 0 {
        2560u32
    } else {
        u32::from(client_req_w.max(client_req_h)).clamp(1280, 3840)
    };
    let mon_long = mw.max(mh);
    if mon_long <= cap_long {
        return (mw as u16, mh as u16);
    }
    let scale = f64::from(cap_long) / f64::from(mon_long);
    let ew = (((f64::from(mw) * scale).round() as u32) & !1).max(2);
    let eh = (((f64::from(mh) * scale).round() as u32) & !1).max(2);
    (
        ew.min(u32::from(u16::MAX)) as u16,
        eh.min(u32::from(u16::MAX)) as u16,
    )
}

/// Fast BPP-driven downscale hold duration (`2.5s`) replacing the old `15s` congestion delay so
/// starved WAN links adapt smoothly before visual artifacts linger.
pub const RESOLUTION_DOWNSCALE_HOLD: std::time::Duration = std::time::Duration::from_millis(2_500);
/// Conservative healthy hold duration (`12s`) required before stepping encode resolution up one rung.
pub const RESOLUTION_UPSCALE_HOLD: std::time::Duration = std::time::Duration::from_secs(12);
/// Anti-thrash cooldown (`12s`) between consecutive MFT resolution restarts (matching the 12s
/// upscale hysteresis and preventing 6 restarts in 63s on constrained WAN policers).
pub const RESOLUTION_RESTART_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(12);

/// Minimum relative bitrate delta (`8%`) that triggers an in-place dynamic encoder bitrate update.
pub const DYNAMIC_BITRATE_UPDATE_MIN_PCT: u32 = 8;
/// Minimum absolute bitrate delta (`200 kbps`) floor for in-place dynamic encoder bitrate updates.
pub const DYNAMIC_BITRATE_UPDATE_MIN_KBPS: u32 = 200;

/// Minimum interval between consecutive *upward* `ICodecAPI` bitrate raises so NVENC is never
/// hammered every 250ms during bandwidth ramps while downward congestion cuts remain immediate.
pub const DYNAMIC_BITRATE_RAISE_MIN_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(500);

/// Returns `true` when `desired_kbps` differs enough from `last_kbps` to justify an in-place
/// `ICodecAPI` bitrate/VBV update without spamming NVENC reconfiguration on tiny high-bitrate
/// oscillations:
/// - Requires `delta_kbps >= max(200 kbps, 8% of last_kbps)` (so 800–2000 kbps tracks 200 kbps
///   changes promptly while 35–50 Mbps ignores sub-3 Mbps `+1250 kbps` / FEC wobble), OR
/// - Reaching either ABR boundary (`<= 800` or `>= 50_000` kbps) with `delta_kbps >= 1_000` (or
///   `>= 200` at the 800 kbps floor) so recovery cleanly converges to full 50 Mbps and low-bitrate
///   WAN floors never deadlock with `UnifiedRateController`.
pub fn should_apply_dynamic_bitrate_update(last_kbps: u32, desired_kbps: u32) -> bool {
    let delta_kbps = desired_kbps.abs_diff(last_kbps);
    if delta_kbps == 0 {
        return false;
    }
    if desired_kbps >= 50_000 && last_kbps < 50_000 && delta_kbps >= 1_000 {
        return true;
    }
    if desired_kbps <= 800 && last_kbps > 800 && delta_kbps >= DYNAMIC_BITRATE_UPDATE_MIN_KBPS {
        return true;
    }
    let rel_threshold = (last_kbps.saturating_mul(DYNAMIC_BITRATE_UPDATE_MIN_PCT)) / 100;
    delta_kbps >= rel_threshold.max(DYNAMIC_BITRATE_UPDATE_MIN_KBPS)
}

/// Time-gated wrapper around [`should_apply_dynamic_bitrate_update`]: downward congestion cuts
/// apply immediately (`0ms` delay), while upward raises are rate-limited to `>= 500ms`.
pub fn should_apply_dynamic_bitrate_update_timed(
    last_kbps: u32,
    desired_kbps: u32,
    since_last_update: std::time::Duration,
) -> bool {
    if !should_apply_dynamic_bitrate_update(last_kbps, desired_kbps) {
        return false;
    }
    if desired_kbps < last_kbps {
        true
    } else {
        since_last_update >= DYNAMIC_BITRATE_RAISE_MIN_INTERVAL
    }
}

/// Pure encoder-only BPP-driven resolution hysteresis ladder (`base -> 1920 -> 1600 -> 1280`).
///
/// Integrates shared [`vela_transport::rate_control::BppDrsController`] (`>= 0.035 BPP` target,
/// `2.5s` fast downscale / `12s` conservative upscale) while keeping `on_sample` compatible with
/// session telemetry ticks and allowing low-BPP downscales without waiting for `loss >= 3%`.
/// Never alters physical display settings or virtual display driver modes.
#[derive(Clone, Debug)]
pub struct EncodeResolutionLadder {
    base_width: u16,
    base_height: u16,
    rungs: Vec<u16>,
    rung_index: usize,
    congested_since: Option<std::time::Instant>,
    healthy_since: Option<std::time::Instant>,
    last_step_at: Option<std::time::Instant>,
    bpp_drs: vela_transport::rate_control::BppDrsController,
    last_bpp_advice: Option<vela_transport::rate_control::BppDrsAdvice>,
}

impl EncodeResolutionLadder {
    pub fn new(base_width: u16, base_height: u16) -> Self {
        Self::with_base_fps_and_priority(
            base_width,
            base_height,
            60,
            vela_transport::rate_control::BppDrsPriority::Sharpness,
        )
    }

    /// Creates a motion-prioritized resolution ladder (`BppDrsPriority::SmoothMotion`) that
    /// preserves silky `60fps` across spatial rungs and jumps directly to the target BPP rung in
    /// one MFT restart with wide upscale deadband (`52 mBPP / 15s`).
    pub fn new_smooth_motion(base_width: u16, base_height: u16) -> Self {
        Self::with_base_fps_and_priority(
            base_width,
            base_height,
            60,
            vela_transport::rate_control::BppDrsPriority::SmoothMotion,
        )
    }

    pub fn with_base_fps(base_width: u16, base_height: u16, base_fps: u32) -> Self {
        Self::with_base_fps_and_priority(
            base_width,
            base_height,
            base_fps,
            vela_transport::rate_control::BppDrsPriority::Sharpness,
        )
    }

    pub fn with_base_fps_and_priority(
        base_width: u16,
        base_height: u16,
        base_fps: u32,
        priority: vela_transport::rate_control::BppDrsPriority,
    ) -> Self {
        let bw = base_width.max(2) & !1;
        let bh = base_height.max(2) & !1;
        let base_long = bw.max(bh);
        let mut rungs = vec![base_long];
        for cand in [1920u16, 1600u16, 1280u16] {
            if cand < base_long {
                rungs.push(cand);
            }
        }
        Self {
            base_width: bw,
            base_height: bh,
            rungs,
            rung_index: 0,
            congested_since: None,
            healthy_since: None,
            last_step_at: None,
            bpp_drs: vela_transport::rate_control::BppDrsController::with_priority(
                u32::from(bw),
                u32::from(bh),
                base_fps,
                priority,
            ),
            last_bpp_advice: None,
        }
    }

    pub fn rungs(&self) -> &[u16] {
        &self.rungs
    }

    pub fn base_dimensions(&self) -> (u16, u16) {
        (self.base_width, self.base_height)
    }

    pub fn current_dimensions(&self) -> (u16, u16) {
        if self.rung_index == 0 {
            return (self.base_width, self.base_height);
        }
        let target_long = self.rungs[self.rung_index];
        compute_encode_dimensions(self.base_width, self.base_height, target_long, target_long)
    }

    pub fn current_long_edge(&self) -> u16 {
        self.rungs[self.rung_index]
    }

    pub fn is_downscaled(&self) -> bool {
        self.rung_index > 0
    }

    pub fn last_bpp_advice(&self) -> Option<vela_transport::rate_control::BppDrsAdvice> {
        self.last_bpp_advice
    }

    pub fn set_base_fps(&mut self, base_fps: u32) {
        self.bpp_drs.set_base_geometry(
            u32::from(self.base_width),
            u32::from(self.base_height),
            base_fps,
        );
    }

    pub fn reset_base(&mut self, base_width: u16, base_height: u16) {
        let (_, _, fps) = self.bpp_drs.base_geometry();
        let priority = self.bpp_drs.priority();
        *self = Self::with_base_fps_and_priority(base_width, base_height, fps, priority);
    }

    /// Returns the long-edge dimension that the next upscale step would move to, if downscaled.
    pub fn next_upscale_long_edge(&self) -> Option<u16> {
        self.rung_index
            .checked_sub(1)
            .map(|next_idx| self.rungs[next_idx])
    }

    /// Records an external MFT resolution transition (e.g. from [`FourKBitrateDownscaleGuard`])
    /// so both guards share the [`RESOLUTION_RESTART_COOLDOWN`] window.
    pub fn record_external_step(&mut self, now: std::time::Instant) {
        self.last_step_at = Some(now);
        self.congested_since = None;
        self.healthy_since = None;
    }

    /// Evaluates one direct Bits-Per-Pixel (BPP) DRS tick using shared
    /// [`vela_transport::rate_control::BppDrsController`], stepping temporal FPS (`120 -> 60 -> 30`)
    /// before spatial rungs (`base -> 1920 -> 1600 -> 1280`) with `2.5s` downscale / `12s` upscale
    /// hysteresis and zero downscaling when `is_static_text == true`.
    ///
    /// Returns `Some((new_w, new_h, advice, stepped_down))` whenever spatial resolution changes.
    pub fn on_bpp_sample(
        &mut self,
        now: std::time::Instant,
        bitrate_kbps: u32,
        is_static_text: bool,
    ) -> Option<(u16, u16, vela_transport::rate_control::BppDrsAdvice, bool)> {
        self.on_bpp_sample_guarded(now, bitrate_kbps, is_static_text, true)
    }

    pub fn on_bpp_sample_guarded(
        &mut self,
        now: std::time::Instant,
        bitrate_kbps: u32,
        is_static_text: bool,
        allow_upscale: bool,
    ) -> Option<(u16, u16, vela_transport::rate_control::BppDrsAdvice, bool)> {
        let advice = self.bpp_drs.update(bitrate_kbps, is_static_text, now);
        self.last_bpp_advice = Some(advice);

        let desired_long = u16::try_from(advice.max_long_edge).unwrap_or(u16::MAX);
        let desired_idx = self
            .rungs
            .iter()
            .position(|&r| r <= desired_long)
            .unwrap_or(self.rungs.len().saturating_sub(1));

        if desired_idx == self.rung_index {
            return None;
        }
        if desired_idx < self.rung_index && !allow_upscale {
            return None;
        }
        let in_restart_cooldown = self
            .last_step_at
            .is_some_and(|prev| now.saturating_duration_since(prev) < RESOLUTION_RESTART_COOLDOWN);
        if in_restart_cooldown {
            return None;
        }

        let stepped_down = desired_idx > self.rung_index;
        self.rung_index = desired_idx;
        self.congested_since = None;
        self.healthy_since = None;
        self.last_step_at = Some(now);
        let (w, h) = self.current_dimensions();
        Some((w, h, advice, stepped_down))
    }

    /// Evaluates one telemetry tick with fast BPP-aligned hysteresis (`2.5s` downscale / `12s`
    /// upscale / `3s` restart cooldown).
    ///
    /// - Downscales when `bitrate_reduced && (congested || !healthy)` persists for `>= 2.5s`,
    ///   allowing low-BPP starved WAN links to downscale cleanly WITHOUT waiting for `loss >= 3%`
    ///   while keeping healthy LAN/WAN streams (`healthy == true` or `!bitrate_reduced`) native.
    /// - Upscales one rung at a time after `>= 12s` of sustained healthy ticks.
    pub fn on_sample(
        &mut self,
        now: std::time::Instant,
        congested: bool,
        bitrate_reduced: bool,
        healthy: bool,
    ) -> Option<(u16, u16, bool)> {
        let in_restart_cooldown = self
            .last_step_at
            .is_some_and(|prev| now.saturating_duration_since(prev) < RESOLUTION_RESTART_COOLDOWN);
        let should_downscale = bitrate_reduced && (congested || !healthy);
        if should_downscale {
            self.healthy_since = None;
            let since = *self.congested_since.get_or_insert(now);
            if !in_restart_cooldown
                && self.rung_index + 1 < self.rungs.len()
                && now.saturating_duration_since(since) >= RESOLUTION_DOWNSCALE_HOLD
            {
                self.rung_index += 1;
                self.congested_since = None;
                self.last_step_at = Some(now);
                let (w, h) = self.current_dimensions();
                return Some((w, h, true));
            }
            return None;
        }
        self.congested_since = None;

        if healthy && self.rung_index > 0 {
            let since = *self.healthy_since.get_or_insert(now);
            if !in_restart_cooldown
                && now.saturating_duration_since(since) >= RESOLUTION_UPSCALE_HOLD
            {
                self.rung_index -= 1;
                self.healthy_since = None;
                self.last_step_at = Some(now);
                let (w, h) = self.current_dimensions();
                return Some((w, h, false));
            }
            return None;
        }
        self.healthy_since = None;
        None
    }
}

/// Minimum display long edge (`3000 px`) treated as a 4K physical display for bitrate-driven
/// automatic GPU downscaling.
pub const FOUR_K_DOWNSCALE_MIN_WIDTH: u16 = 3_000;
/// Active bitrate threshold (`< 18_000 kbps`) below which a 4K physical display scales down to
/// `1440p` or `1080p` to preserve bits-per-pixel clarity (`>= 0.10 bpp`).
pub const FOUR_K_DOWNSCALE_BITRATE_KBPS: u32 = 18_000;
/// Active bitrate recovery threshold (`>= 24_000 kbps`) required to restore native 4K encoding.
pub const FOUR_K_RESTORE_BITRATE_KBPS: u32 = 24_000;
/// Target minimum bits-per-pixel (`0.10 bpp`) used when choosing between `1440p` (`2560`) and
/// `1080p` (`1920`) downscale targets for a 4K display.
pub const FOUR_K_TARGET_MIN_BPP: f64 = 0.10;
/// Sustained low-bitrate hold (`6s`) before downscaling a 4K display.
pub const FOUR_K_DOWNSCALE_HOLD: std::time::Duration = std::time::Duration::from_secs(6);
/// Sustained high-bitrate hold (`8s`) before restoring a downscaled 4K display to native 4K.
pub const FOUR_K_RESTORE_HOLD: std::time::Duration = std::time::Duration::from_secs(8);

/// Computes encoded bits-per-pixel (`bpp`) for `(width, height)` at `bitrate_kbps` and `fps`.
pub fn compute_encode_bpp(width: u16, height: u16, bitrate_kbps: u32, fps: u8) -> f64 {
    let pixels_per_sec = f64::from(width.max(2)) * f64::from(height.max(2)) * f64::from(fps.max(1));
    (f64::from(bitrate_kbps) * 1_000.0) / pixels_per_sec
}

/// Pure hysteresis state machine that automatically GPU-downscales 4K physical displays
/// (`width >= 3000`) to `1440p` or `1080p` when sustained active bitrate drops `< 18_000 kbps`
/// (preserving `>= 0.10 bpp`), and restores native 4K once bitrate recovers `>= 24_000 kbps`.
/// Never alters the physical monitor's Windows resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FourKBitrateDownscaleGuard {
    base_width: u16,
    base_height: u16,
    active_long_edge: Option<u16>,
    low_bitrate_since: Option<std::time::Instant>,
    high_bitrate_since: Option<std::time::Instant>,
    last_transition_at: Option<std::time::Instant>,
}

impl FourKBitrateDownscaleGuard {
    pub fn new(base_width: u16, base_height: u16) -> Self {
        Self {
            base_width: base_width.max(2) & !1,
            base_height: base_height.max(2) & !1,
            active_long_edge: None,
            low_bitrate_since: None,
            high_bitrate_since: None,
            last_transition_at: None,
        }
    }

    pub fn reset_base(&mut self, base_width: u16, base_height: u16) {
        *self = Self::new(base_width, base_height);
    }

    pub fn base_dimensions(&self) -> (u16, u16) {
        (self.base_width, self.base_height)
    }

    pub fn is_4k_display(&self) -> bool {
        self.base_width.max(self.base_height) >= FOUR_K_DOWNSCALE_MIN_WIDTH
    }

    pub fn is_downscaled(&self) -> bool {
        self.active_long_edge.is_some()
    }

    /// Syncs this guard's active ceiling & 45s restart cooldown after an external resolution step
    /// (e.g. from [`EncodeResolutionLadder`]) so neither guard flaps back-to-back or gets stranded.
    /// Clamps the tracked floor to `>= 1920` so `EncodeResolutionLadder` can always recover
    /// `1280 -> 1600 -> 1920` once congestion clears.
    pub fn sync_external_transition(
        &mut self,
        now: std::time::Instant,
        active_w: u16,
        active_h: u16,
    ) {
        let base_long = self.base_width.max(self.base_height);
        let active_long = active_w.max(active_h);
        self.active_long_edge = if active_long < base_long {
            Some(active_long.max(1920))
        } else {
            None
        };
        self.low_bitrate_since = None;
        self.high_bitrate_since = None;
        self.last_transition_at = Some(now);
    }

    /// Returns `true` when `EncodeResolutionLadder` must not upscale to `candidate_long_edge`
    /// because this 4K physical display's bitrate is still below [`FOUR_K_RESTORE_BITRATE_KBPS`]
    /// (`24 Mbps`) and `candidate_long_edge` exceeds the bitrate-appropriate 4K downscale ceiling
    /// (`1920` or `2560`). Never blocks `1280 -> 1600 -> 1920` recovery.
    pub fn blocks_upscale(
        &self,
        is_physical_display: bool,
        active_bitrate_kbps: u32,
        fps: u8,
        candidate_long_edge: Option<u16>,
    ) -> bool {
        if !is_physical_display || !self.is_4k_display() {
            return false;
        }
        if active_bitrate_kbps >= FOUR_K_RESTORE_BITRATE_KBPS {
            return false;
        }
        let Some(candidate) = candidate_long_edge else {
            return false;
        };
        if self.active_long_edge.is_some() {
            candidate > self.target_downscale_long_edge(active_bitrate_kbps, fps)
        } else {
            false
        }
    }

    pub fn current_dimensions(&self) -> (u16, u16) {
        match self.active_long_edge {
            None => (self.base_width, self.base_height),
            Some(long_edge) => {
                compute_encode_dimensions(self.base_width, self.base_height, long_edge, long_edge)
            }
        }
    }

    /// Chooses the highest downscale target (`2560` / `1440p` or `1920` / `1080p`) that meets
    /// `>= 0.10 bpp` at `(bitrate_kbps, fps)`, falling back to `1080p` (`1920`) when even `1440p`
    /// would sit below `0.10 bpp`.
    pub fn target_downscale_long_edge(&self, bitrate_kbps: u32, fps: u8) -> u16 {
        let (w1440, h1440) =
            compute_encode_dimensions(self.base_width, self.base_height, 2560, 2560);
        if compute_encode_bpp(w1440, h1440, bitrate_kbps, fps) >= FOUR_K_TARGET_MIN_BPP {
            2560
        } else {
            1920
        }
    }

    /// Evaluates one ABR telemetry tick for a physical (non-virtual) display.
    ///
    /// Returns `Some((new_w, new_h, stepped_down))` when a GPU downscale or native-4K restore
    /// transition triggers.
    pub fn on_sample(
        &mut self,
        now: std::time::Instant,
        is_physical_display: bool,
        active_bitrate_kbps: u32,
        fps: u8,
    ) -> Option<(u16, u16, bool)> {
        if !is_physical_display || !self.is_4k_display() {
            self.low_bitrate_since = None;
            self.high_bitrate_since = None;
            return None;
        }
        let in_cooldown = self
            .last_transition_at
            .is_some_and(|prev| now.saturating_duration_since(prev) < RESOLUTION_RESTART_COOLDOWN);

        if active_bitrate_kbps < FOUR_K_DOWNSCALE_BITRATE_KBPS {
            self.high_bitrate_since = None;
            let desired_long = self.target_downscale_long_edge(active_bitrate_kbps, fps);
            let needs_step_down = match self.active_long_edge {
                None => true,
                Some(cur) => desired_long < cur,
            };
            if needs_step_down {
                let since = *self.low_bitrate_since.get_or_insert(now);
                if !in_cooldown && now.saturating_duration_since(since) >= FOUR_K_DOWNSCALE_HOLD {
                    self.active_long_edge = Some(desired_long);
                    self.low_bitrate_since = None;
                    self.last_transition_at = Some(now);
                    let (w, h) = self.current_dimensions();
                    return Some((w, h, true));
                }
            } else {
                self.low_bitrate_since = None;
            }
            return None;
        }
        self.low_bitrate_since = None;

        if self.active_long_edge.is_some() && active_bitrate_kbps >= FOUR_K_RESTORE_BITRATE_KBPS {
            let since = *self.high_bitrate_since.get_or_insert(now);
            if !in_cooldown && now.saturating_duration_since(since) >= FOUR_K_RESTORE_HOLD {
                self.active_long_edge = None;
                self.high_bitrate_since = None;
                self.last_transition_at = Some(now);
                return Some((self.base_width, self.base_height, false));
            }
            return None;
        }
        self.high_bitrate_since = None;
        None
    }
}

/// Coordinates [`EncodeResolutionLadder`] and [`FourKBitrateDownscaleGuard`] on one ABR tick:
/// - Keeps `four_k_guard` synced to `ladder.base_dimensions()`.
/// - Shares the 45s MFT restart cooldown across both guards.
/// - Prevents `EncodeResolutionLadder` from upscaling a 4K physical display above `four_k_guard`'s
///   ceiling while bitrate is still `< 24 Mbps`, and syncs `four_k_guard` on every ladder step.
#[allow(clippy::too_many_arguments)]
pub fn coordinate_resolution_step(
    ladder: &mut EncodeResolutionLadder,
    four_k_guard: &mut FourKBitrateDownscaleGuard,
    now: std::time::Instant,
    is_physical_display: bool,
    is_congested: bool,
    bitrate_reduced: bool,
    can_upscale: bool,
    active_bitrate_kbps: u32,
    fps: u8,
) -> Option<(u16, u16, &'static str)> {
    let base_dims = ladder.base_dimensions();
    if four_k_guard.base_dimensions() != base_dims {
        four_k_guard.reset_base(base_dims.0, base_dims.1);
    }

    let allow_ladder_upscale = can_upscale
        && !four_k_guard.blocks_upscale(
            is_physical_display,
            active_bitrate_kbps,
            fps,
            ladder.next_upscale_long_edge(),
        );
    if let Some((new_w, new_h, stepped_down)) =
        ladder.on_sample(now, is_congested, bitrate_reduced, allow_ladder_upscale)
    {
        four_k_guard.sync_external_transition(now, new_w, new_h);
        let reason = if stepped_down {
            "congestion_resolution"
        } else {
            "recovery"
        };
        return Some((new_w, new_h, reason));
    }

    if !ladder.is_downscaled()
        && let Some((new_w, new_h, stepped_down)) =
            four_k_guard.on_sample(now, is_physical_display, active_bitrate_kbps, fps)
    {
        ladder.record_external_step(now);
        let reason = if stepped_down {
            "4k_bitrate_downscale"
        } else {
            "4k_bitrate_restore"
        };
        return Some((new_w, new_h, reason));
    }

    None
}

/// Decoupled Layer-3 BPP DRS coordinator for `VelaRtc` sessions:
/// - Drives [`EncodeResolutionLadder::on_bpp_sample`] strictly from true Layer-1 pixel media
///   budget (`wire_budget_kbps - audio_kbps`, never divided by `enc_gain_ewma`).
/// - Preserves native resolution when `is_static_text == true` and respects `four_k_guard`
///   4K upscale ceilings while sharing [`RESOLUTION_RESTART_COOLDOWN`] (`12s`).
#[allow(clippy::too_many_arguments)]
pub fn coordinate_resolution_step_bpp(
    ladder: &mut EncodeResolutionLadder,
    four_k_guard: &mut FourKBitrateDownscaleGuard,
    now: std::time::Instant,
    is_physical_display: bool,
    media_budget_kbps: u32,
    is_static_text: bool,
    fps: u8,
) -> Option<(u16, u16, &'static str)> {
    let base_dims = ladder.base_dimensions();
    if four_k_guard.base_dimensions() != base_dims {
        four_k_guard.reset_base(base_dims.0, base_dims.1);
    }

    let allow_upscale = !four_k_guard.blocks_upscale(
        is_physical_display,
        media_budget_kbps,
        fps,
        ladder.next_upscale_long_edge(),
    );
    if let Some((new_w, new_h, _advice, stepped_down)) =
        ladder.on_bpp_sample_guarded(now, media_budget_kbps, is_static_text, allow_upscale)
    {
        four_k_guard.sync_external_transition(now, new_w, new_h);
        let reason = if stepped_down {
            "bpp_drs_downscale"
        } else {
            "bpp_drs_recovery"
        };
        return Some((new_w, new_h, reason));
    }

    None
}

/// Probes whether WGC + Media Foundation hardware encoding is available on this host.
pub fn probe_capture_backend(prefer_codec: VideoCodec) -> CaptureBackendStatus {
    #[cfg(windows)]
    {
        mf_encoder::win32::probe_capture_backend_win32(prefer_codec)
    }
    #[cfg(not(windows))]
    {
        CaptureBackendStatus {
            wgc_available: false,
            mf_hardware_encoder: false,
            active_codec: prefer_codec,
            fallback_reason: Some("WGC/Media Foundation is only available on Windows".to_string()),
        }
    }
}

/// Probes whether the active capture display is currently outputting Windows HDR10 PQ.
pub fn is_display_hdr(prefer_virtual_display: bool, target_device_name: Option<&str>) -> bool {
    #[cfg(windows)]
    {
        sources::win32::resolve_target_hmonitor(prefer_virtual_display, target_device_name)
            .is_some_and(sources::win32::detect_monitor_hdr_mode)
    }
    #[cfg(not(windows))]
    {
        let _ = (prefer_virtual_display, target_device_name);
        false
    }
}

/// Exercises the full shared D3D11 GPU VideoProcessor + DXGI Device Manager zero-copy + Media
/// Foundation Async/Sync hardware encoder pipeline using a synthetic GPU test texture.
pub fn probe_gpu_encoder_pipeline(
    prefer_codec: VideoCodec,
    width: u16,
    height: u16,
    fps: u8,
    frame_count: u32,
) -> Result<String> {
    #[cfg(windows)]
    {
        mf_encoder::win32::probe_gpu_encoder_win32(prefer_codec, width, height, fps, frame_count)
    }
    #[cfg(not(windows))]
    {
        let _ = (prefer_codec, width, height, fps, frame_count);
        anyhow::bail!("GPU encoder probe is only supported on Windows")
    }
}

/// Exercises the shared GPU encoder pipeline with an explicit [`VideoColorMode`] and optional
/// HDR10 FP16 scRGB -> P010 BT.2020 PQ conversion path.
pub fn probe_gpu_encoder_pipeline_with_color(
    prefer_codec: VideoCodec,
    color_mode: VideoColorMode,
    hdr_desktop: bool,
    width: u16,
    height: u16,
    fps: u8,
    frame_count: u32,
) -> Result<String> {
    #[cfg(windows)]
    {
        mf_encoder::win32::probe_gpu_encoder_win32_with_color(
            prefer_codec,
            color_mode,
            hdr_desktop,
            width,
            height,
            fps,
            frame_count,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (
            prefer_codec,
            color_mode,
            hdr_desktop,
            width,
            height,
            fps,
            frame_count,
        );
        anyhow::bail!("GPU encoder probe is only supported on Windows")
    }
}

/// Ensures a `LocalSystem` capture thread successfully attaches to the active input desktop
/// before opening WGC/DXGI/GDI capture resources. Propagates an explicit error and forbids
/// continuing capture whenever desktop switching fails.
pub fn ensure_capture_thread_desktop_for_start<FSwitch>(
    is_system: bool,
    switch_desktop: FSwitch,
) -> Result<()>
where
    FSwitch: FnOnce() -> std::result::Result<String, crate::lock_screen::DesktopSwitchError>,
{
    if !is_system {
        return Ok(());
    }
    switch_desktop()
        .map(|_| ())
        .map_err(|err| anyhow::anyhow!("capture thread desktop switch failed: {err}"))
}

/// Captures the thread's active desktop via GDI (`GetDC(None)` + `BitBlt(SRCCOPY | CAPTUREBLT)` +
/// top-down 32bpp `GetDIBits`) as `(width, height, bgra_bytes)` with opaque alpha (`255`).
pub fn capture_gdi_desktop_bgra() -> Result<(u16, u16, Vec<u8>)> {
    capture_gdi_desktop_bgra_with_cursor(false)
}

/// Captures the thread's active desktop via GDI, optionally compositing the visible Win32 cursor
/// (`draw_cursor == true` when `!client_cursor_enabled`).
pub fn capture_gdi_desktop_bgra_with_cursor(draw_cursor: bool) -> Result<(u16, u16, Vec<u8>)> {
    #[cfg(windows)]
    {
        sources::win32::capture_gdi_desktop_bgra_win32(draw_cursor)
    }
    #[cfg(not(windows))]
    {
        let _ = draw_cursor;
        anyhow::bail!("GDI desktop capture is only available on Windows")
    }
}

/// Captures the thread's active desktop via GDI and encodes a lossless crisp PNG [`EncodedStillFrame`].
pub fn capture_gdi_still_frame(gop_id: u32, frame_id: u32) -> Result<EncodedStillFrame> {
    capture_gdi_still_frame_with_cursor(gop_id, frame_id, false)
}

/// Captures the thread's active desktop via GDI (optionally compositing the cursor) and encodes
/// a compact 1080p-capped [`EncodedStillFrame`] (`StillFormat::Jpeg` via native WIC on Windows
/// with automatic `StillFormat::Png` fallback).
pub fn capture_gdi_still_frame_with_cursor(
    gop_id: u32,
    frame_id: u32,
    draw_cursor: bool,
) -> Result<EncodedStillFrame> {
    let (w, h, bgra) = capture_gdi_desktop_bgra_with_cursor(draw_cursor)?;
    still_worker::build_lock_screen_still_frame(
        gop_id,
        frame_id,
        &bgra,
        u32::from(w),
        u32::from(h),
        usize::from(w) * 4,
    )
}

/// Computes even, aspect-preserving on-demand snapshot dimensions (`>= 16px`, `<= 3840px`).
pub fn compute_snapshot_dimensions(src_w: u32, src_h: u32, max_width: u16) -> (u16, u16) {
    let sw = src_w.max(16);
    let sh = src_h.max(16);
    let cap_w = if max_width == 0 {
        sw.min(vela_protocol::SNAPSHOT_MAX_WIDTH as u32)
    } else {
        u32::from(max_width).clamp(64, vela_protocol::SNAPSHOT_MAX_WIDTH as u32)
    };
    let scale = (f64::from(cap_w) / f64::from(sw)).min(1.0);
    let rw = (((f64::from(sw) * scale).round() as u32) & !1).max(16);
    let rh = (((f64::from(sh) * scale).round() as u32) & !1).max(16);
    (
        rw.min(u32::from(u16::MAX)) as u16,
        rh.min(u32::from(u16::MAX)) as u16,
    )
}

/// Computes GDI readback target dimensions `(read_w, read_h, use_stretch_blt)`.
///
/// For full-monitor captures (`window_id` is `None` or `Some(0)`), when the requested `max_width`
/// downscales the monitor, we downscale directly in Win32 GDI via `HALFTONE` `StretchBlt` into a
/// smaller bitmap BEFORE `GetDIBits` (cutting 4K -> 1280px pixel readback by ~9x).
/// Window captures (`window_id = Some(wid)`) keep native dimensions so `PrintWindow` renders cleanly.
pub fn compute_gdi_readback_dimensions(
    cap_w: i32,
    cap_h: i32,
    window_id: Option<u32>,
    max_width: u16,
) -> (i32, i32, bool) {
    let w = cap_w.max(16);
    let h = cap_h.max(16);
    if window_id.is_some_and(|wid| wid != 0) {
        return (w, h, false);
    }
    let (dst_w, dst_h) = compute_snapshot_dimensions(w as u32, h as u32, max_width);
    let dw = i32::from(dst_w);
    let dh = i32::from(dst_h);
    if dw < w || dh < h {
        (dw, dh, true)
    } else {
        (w, h, false)
    }
}

/// Captures a single on-demand high-resolution snapshot for `ControlMessage::SnapshotRequest`,
/// targeting either a specific window (`window_id`) or a monitor rectangle (`monitor_bounds`).
/// Works with zero persistent WGC/NVENC encoder overhead even when live video is paused.
pub fn capture_on_demand_snapshot(
    request_id: u32,
    monitor_bounds: (i32, i32, i32, i32),
    window_id: Option<u32>,
    max_width: u16,
    format: vela_protocol::StillFormat,
) -> Result<EncodedStillFrame> {
    #[cfg(windows)]
    {
        let (src_w, src_h, bgra) =
            capture_region_or_window_bgra_win32(monitor_bounds, window_id, max_width)?;
        let (dst_w, dst_h) = compute_snapshot_dimensions(src_w, src_h, max_width);
        let max_edge = u32::from(dst_w.max(dst_h));
        still_worker::build_on_demand_snapshot(
            vela_protocol::SNAPSHOT_GOP_ID,
            request_id,
            &bgra,
            src_w,
            src_h,
            (src_w as usize) * 4,
            max_edge,
            format,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (request_id, monitor_bounds, window_id, max_width, format);
        anyhow::bail!("on-demand snapshot capture is only available on Windows")
    }
}

#[cfg(windows)]
fn capture_region_or_window_bgra_win32(
    monitor_bounds: (i32, i32, i32, i32),
    window_id: Option<u32>,
    max_width: u16,
) -> Result<(u32, u32, Vec<u8>)> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
        CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, HALFTONE,
        HDC, ReleaseDC, SRCCOPY, SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, PW_RENDERFULLCONTENT};
    use windows_core::BOOL;

    // `user32!PrintWindow` is declared directly via Rust 2024 `unsafe extern "system"` because
    // `Win32_Storage_Xps` is not in `windows/Cargo.toml`'s feature list (matching `windows_mgr.rs`).
    #[link(name = "user32")]
    unsafe extern "system" {
        fn PrintWindow(hwnd: HWND, hdc_blt: HDC, n_flags: u32) -> BOOL;
    }

    let (cap_x, cap_y, cap_w, cap_h, target_hwnd) = if let Some(wid) = window_id
        && wid != 0
    {
        let hwnd = HWND(wid as usize as *mut core::ffi::c_void);
        let mut wr = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut wr) }.is_err() {
            anyhow::bail!("Window #{wid} not found");
        }
        let w = (wr.right - wr.left).max(16);
        let h = (wr.bottom - wr.top).max(16);
        (wr.left, wr.top, w, h, Some(hwnd))
    } else {
        let (l, t, w, h) = monitor_bounds;
        (l, t, w.max(16), h.max(16), None)
    };

    let (read_w, read_h, use_stretch_blt) =
        compute_gdi_readback_dimensions(cap_w, cap_h, window_id, max_width);

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            anyhow::bail!("GetDC(None) failed");
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            anyhow::bail!("CreateCompatibleDC failed");
        }
        let bmp = CreateCompatibleBitmap(screen_dc, read_w, read_h);
        if bmp.is_invalid() {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            anyhow::bail!("CreateCompatibleBitmap failed");
        }
        let old = SelectObject(mem_dc, bmp.into());

        let mut captured = false;
        if let Some(hwnd) = target_hwnd {
            // PW_RENDERFULLCONTENT (0x00000002) captures DWM/Electron/Chromium windows cleanly.
            captured = PrintWindow(hwnd, mem_dc, PW_RENDERFULLCONTENT).as_bool();
        }
        if !captured {
            if use_stretch_blt {
                let _ = SetStretchBltMode(mem_dc, HALFTONE);
                let _ = SetBrushOrgEx(mem_dc, 0, 0, None);
                captured = StretchBlt(
                    mem_dc,
                    0,
                    0,
                    read_w,
                    read_h,
                    Some(screen_dc),
                    cap_x,
                    cap_y,
                    cap_w,
                    cap_h,
                    SRCCOPY | CAPTUREBLT,
                )
                .as_bool();
            } else {
                captured = BitBlt(
                    mem_dc,
                    0,
                    0,
                    read_w,
                    read_h,
                    Some(screen_dc),
                    cap_x,
                    cap_y,
                    SRCCOPY | CAPTUREBLT,
                )
                .is_ok();
            }
        }

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: read_w,
                biHeight: -read_h, // top-down BGRA
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let _ = SelectObject(mem_dc, old);
        let mut bgra = vec![0u8; (read_w as usize) * (read_h as usize) * 4];
        let lines = if captured {
            GetDIBits(
                mem_dc,
                bmp,
                0,
                read_h as u32,
                Some(bgra.as_mut_ptr().cast()),
                &mut bmi,
                DIB_RGB_COLORS,
            )
        } else {
            0
        };

        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);

        if lines == 0 {
            anyhow::bail!("GDI/PrintWindow snapshot readback failed");
        }
        for px in bgra.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Ok((read_w as u32, read_h as u32, bgra))
    }
}

/// Acquires `lock` and invokes `op` ONLY if `stop_flag` is still clear both BEFORE and AFTER
/// waiting on the lifecycle mutex. Prevents detached zombie capture threads (queued behind a slow
/// `MfEncoderSession::open` or teardown) from spawning dead pipelines after disconnect.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn run_with_lifecycle_lock_if_not_stopped<T, F>(
    lock: &std::sync::Mutex<()>,
    stop_flag: Option<&AtomicBool>,
    op: F,
) -> Result<T>
where
    F: FnOnce() -> Result<T>,
{
    if stop_flag.is_some_and(|f| f.load(Ordering::Relaxed)) {
        anyhow::bail!("capture stopped before acquiring pipeline lifecycle lock");
    }
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    if stop_flag.is_some_and(|f| f.load(Ordering::Relaxed)) {
        anyhow::bail!("capture stopped while waiting for pipeline lifecycle lock");
    }
    op()
}

/// Native WGC/DXGI + D3D11 VideoProcessor + Media Foundation capture session wrapper.
pub struct CapturePipeline {
    #[cfg(windows)]
    inner: windows_pipeline::WgcMfPipeline,
    #[cfg(not(windows))]
    _config: CaptureConfig,
    #[cfg(not(windows))]
    _extras: CaptureExtras,
}

impl CapturePipeline {
    pub fn start(config: CaptureConfig) -> Result<Self> {
        Self::start_with_extras(config, CaptureExtras::default())
    }

    pub fn start_with_extras(config: CaptureConfig, extras: CaptureExtras) -> Result<Self> {
        Self::start_with_extras_and_stop(config, extras, None)
    }

    pub fn start_with_extras_and_stop(
        config: CaptureConfig,
        extras: CaptureExtras,
        stop_flag: Option<&AtomicBool>,
    ) -> Result<Self> {
        #[cfg(windows)]
        {
            let inner =
                windows_pipeline::WgcMfPipeline::start_with_stop(config, extras, stop_flag)?;
            Ok(Self { inner })
        }
        #[cfg(not(windows))]
        {
            let _ = (&config, &extras, stop_flag);
            anyhow::bail!("WGC + Media Foundation capture is only supported on Windows 10/11")
        }
    }

    pub fn active_dimensions(&self) -> (u16, u16) {
        #[cfg(windows)]
        {
            (self.inner.enc_width, self.inner.enc_height)
        }
        #[cfg(not(windows))]
        {
            (self._config.width, self._config.height)
        }
    }

    pub fn active_codec(&self) -> VideoCodec {
        #[cfg(windows)]
        {
            self.inner.codec
        }
        #[cfg(not(windows))]
        {
            self._config.codec
        }
    }

    pub fn active_color_profile(&self) -> CaptureColorProfile {
        #[cfg(windows)]
        {
            self.inner.color_profile
        }
        #[cfg(not(windows))]
        {
            let _ = &self._extras;
            CaptureColorProfile::Sdr8Bit420Bt709
        }
    }

    pub fn is_hardware_encoder(&self) -> bool {
        #[cfg(windows)]
        {
            self.inner.is_hw_encoder
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn is_gpu_zero_copy(&self) -> bool {
        #[cfg(windows)]
        {
            self.inner.dxgi_zero_copy
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn is_ten_bit(&self) -> bool {
        self.active_color_profile().is_ten_bit()
    }

    pub fn active_target_info(&self) -> (Option<String>, bool) {
        #[cfg(windows)]
        {
            (
                self.inner.resolved_device_name.clone(),
                self.inner.resolved_is_virtual,
            )
        }
        #[cfg(not(windows))]
        {
            (
                self._extras.target_device_name.clone(),
                self._config.prefer_virtual_display,
            )
        }
    }

    pub fn set_hide_cursor(&mut self, hide: bool) {
        #[cfg(windows)]
        {
            self.inner.set_hide_cursor(hide);
        }
        #[cfg(not(windows))]
        {
            let _ = hide;
        }
    }

    pub fn set_bitrate_kbps(&mut self, kbps: u32) {
        #[cfg(windows)]
        {
            self.inner.set_bitrate_kbps(kbps);
        }
        #[cfg(not(windows))]
        {
            let _ = kbps;
        }
    }

    pub fn poll_encoded_frame(
        &mut self,
        force_keyframe: bool,
    ) -> Result<Option<EncodedVideoFrame>> {
        self.poll_encoded_frame_with_wait_info(force_keyframe)
            .map(|(frame, _)| frame)
    }

    /// Like [`Self::poll_encoded_frame`], also returning `true` when the underlying capture source
    /// already blocked on a kernel wait event (DXGI `AcquireNextFrame(wait_ms > 0)`) and timed out
    /// without a frame, so the capture loop skips redundant blind sleeps.
    pub(crate) fn poll_encoded_frame_with_wait_info(
        &mut self,
        force_keyframe: bool,
    ) -> Result<(Option<EncodedVideoFrame>, bool)> {
        #[cfg(windows)]
        {
            self.inner.poll_encoded_frame_with_wait_info(force_keyframe)
        }
        #[cfg(not(windows))]
        {
            let _ = (&self._config, force_keyframe);
            Ok((None, false))
        }
    }

    /// Non-blockingly drains any additional encoded frames already queued inside a pipelined
    /// Async MFT encoder so multi-output bursts are delivered immediately without frame-budget sleep.
    pub fn poll_queued_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
        #[cfg(windows)]
        {
            self.inner.poll_queued_encoded_frame()
        }
        #[cfg(not(windows))]
        {
            Ok(None)
        }
    }

    pub fn capture_still_raw_into(
        &mut self,
        out_buf: &mut Vec<u8>,
    ) -> Result<Option<(u32, u32, usize, u32)>> {
        #[cfg(windows)]
        {
            self.inner.capture_still_raw_into(out_buf)
        }
        #[cfg(not(windows))]
        {
            let _ = (&self._config, &self._extras, out_buf);
            Ok(None)
        }
    }

    /// Phase 1 (non-blocking): schedules GPU scale + `CopyResource` into `still_staging_bgra`.
    pub fn begin_still_readback(&mut self) -> Result<bool> {
        #[cfg(windows)]
        {
            self.inner.begin_still_readback()
        }
        #[cfg(not(windows))]
        {
            let _ = (&self._config, &self._extras);
            Ok(false)
        }
    }

    /// Phase 2 (non-blocking): polls `still_staging_bgra` via `D3D11_MAP_FLAG_DO_NOT_WAIT`.
    pub fn poll_still_readback_into(&mut self, out_buf: &mut Vec<u8>) -> Result<StillReadbackPoll> {
        #[cfg(windows)]
        {
            self.inner.poll_still_readback_into(out_buf)
        }
        #[cfg(not(windows))]
        {
            let _ = (&self._config, &self._extras, out_buf);
            Ok(StillReadbackPoll::NotAvailable)
        }
    }

    /// Cancels any pending Phase 1 staging readback immediately when live motion resumes.
    pub fn cancel_still_readback(&mut self) {
        #[cfg(windows)]
        {
            self.inner.cancel_still_readback();
        }
    }

    pub fn capture_still_frame(
        &mut self,
        gop_id: u32,
        frame_id: u32,
    ) -> Result<Option<EncodedStillFrame>> {
        let mut raw = Vec::new();
        let Some((w, h, stride, max_long_edge)) = self.capture_still_raw_into(&mut raw)? else {
            return Ok(None);
        };
        let encoded = still_worker::build_still_frame_png(
            gop_id,
            frame_id,
            &raw,
            w,
            h,
            stride,
            max_long_edge,
        )?;
        Ok(Some(encoded))
    }

    pub fn try_capture_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
        self.poll_encoded_frame(false)
    }
}

pub const CAPTURE_START_FAST_RETRY_DELAY: std::time::Duration =
    std::time::Duration::from_millis(80);
pub const CAPTURE_START_FAST_RETRY_ATTEMPTS: u32 = 6;
pub const CAPTURE_TARGET_REBIND_ATTEMPT: u32 = 6;
pub const CAPTURE_PHYSICAL_FALLBACK_ATTEMPT: u32 = 12;
pub const CAPTURE_START_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(500);
pub const CAPTURE_RECOVER_DELAY: std::time::Duration = std::time::Duration::from_millis(300);
pub const CAPTURE_RETRY_SLICE: std::time::Duration = std::time::Duration::from_millis(50);
pub const CAPTURE_WARM_PAUSE_SLICE: std::time::Duration = std::time::Duration::from_millis(10);
pub const CAPTURE_CONSECUTIVE_ERROR_THRESHOLD: u32 = 3;

pub fn capture_start_retry_delay(attempt: u32) -> std::time::Duration {
    if attempt > 0 && attempt <= CAPTURE_START_FAST_RETRY_ATTEMPTS {
        CAPTURE_START_FAST_RETRY_DELAY
    } else {
        CAPTURE_START_RETRY_DELAY
    }
}

/// Computes bounded progressive recovery backoff for display-switch DXGI/WGC pipeline reopens
/// (`80ms -> 150ms -> 250ms -> base_recover_delay`), capped at `base_recover_delay` so unit tests
/// with small delays stay fast and live switches recover in sub-100ms on first transient loss.
pub fn capture_recover_delay(
    consecutive_reopens: u32,
    base_recover_delay: std::time::Duration,
) -> std::time::Duration {
    let step_ms = match consecutive_reopens {
        0 | 1 => 80,
        2 => 150,
        3 => 250,
        _ => 300,
    };
    std::time::Duration::from_millis(step_ms).min(base_recover_delay)
}

/// Returns `(allow_virtual_rebind, allow_physical_fallback)` for a given `start_failures` count.
///
/// Preserves strict target device binding during short mode-set transitions (`< 6` attempts / ~480ms),
/// then allows rebinding to a renumbered live virtual display (`>= 6`), and finally permits clean
/// primary physical fallback (`>= 12`) if the virtual display truly disappeared.
pub const fn capture_target_fallback_stage(
    start_failures: u32,
    prefer_virtual: bool,
    has_explicit_target: bool,
) -> (bool, bool) {
    let allow_virtual_rebind =
        prefer_virtual && has_explicit_target && start_failures >= CAPTURE_TARGET_REBIND_ATTEMPT;
    let allow_physical_fallback =
        prefer_virtual && start_failures >= CAPTURE_PHYSICAL_FALLBACK_ATTEMPT;
    (allow_virtual_rebind, allow_physical_fallback)
}

pub fn should_log_capture_retry(attempt: u32) -> bool {
    attempt == 1 || (attempt > 0 && attempt.is_multiple_of(10))
}

/// Computes safe aspect-preserving fallback encode dimensions when a hardware or software Media
/// Foundation encoder rejects tall portrait or high-resolution modes (e.g. `1848x2960` exceeding
/// H.264/HEVC MFT `2160`/`2304` height limits on Intel/AMD/SW encoders).
pub fn fallback_mft_encode_dimensions(enc_w: u16, enc_h: u16) -> Option<(u16, u16)> {
    const SAFE_MAX_LONG_EDGE: u16 = 2160;
    if enc_h <= SAFE_MAX_LONG_EDGE && enc_w <= 2560 {
        return None;
    }
    let (fb_w, fb_h) =
        compute_encode_dimensions(enc_w, enc_h, SAFE_MAX_LONG_EDGE, SAFE_MAX_LONG_EDGE);
    if fb_w == enc_w && fb_h == enc_h {
        None
    } else {
        Some((fb_w, fb_h))
    }
}

/// Returns `true` when a capture poll error represents a transient or structural desktop topology,
/// GPU/DXGI output loss, or WGC surface size transition that requires immediate pipeline reopening
/// rather than waiting through multi-frame retry ticks.
pub fn is_immediate_pipeline_reopen_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    const REOPEN_MARKERS: &[&str] = &[
        "contentsize changed",
        "desktop duplication access lost",
        "dxgi_error_access_lost",
        "0x887a0026",
        "dxgi_error_device_removed",
        "0x887a0005",
        "dxgi_error_device_reset",
        "0x887a0007",
        "dxgi_error_not_found",
        "0x887a0002",
        "dxgi_error_not_currently_available",
        "0x887a0022",
        "dxgi_error_invalid_call",
        "0x887a0001",
        "dxgi_error_session_disconnected",
        "0x887a0028",
        "dxgi_error_unsupported",
        "0x887a0004",
        "e_accessdenied",
        "0x80070005",
    ];
    REOPEN_MARKERS.iter().any(|marker| msg.contains(marker))
}

pub fn should_restart_pipeline_after_error(consecutive_errors: u32) -> bool {
    consecutive_errors >= CAPTURE_CONSECUTIVE_ERROR_THRESHOLD
}

fn sleep_interruptible(
    total: std::time::Duration,
    slice: std::time::Duration,
    is_cancelled: impl Fn() -> bool,
) {
    let step = slice.max(std::time::Duration::from_millis(1));
    let deadline = std::time::Instant::now() + total;
    while !is_cancelled() {
        let now = std::time::Instant::now();
        if now >= deadline {
            break;
        }
        std::thread::sleep((deadline - now).min(step));
    }
}

/// Persists strictly monotonic `(gop_id, frame_id)` numbering across internal `CapturePipeline`
/// error recoveries inside `spawn_capture_loop_with_still`, keeping video headers and
/// `StillFrameDebouncer` / `EncodedStillFrame` anchors in lockstep so recovered IDRs and stills
/// are never dropped by `SendVideoState` or viewer reorder/still gates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MonotonicCaptureIdTracker {
    epoch_base_gop: u32,
    epoch_base_frame: u32,
    emitted_max_gop: u32,
    emitted_max_frame: u32,
}

impl MonotonicCaptureIdTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Commits the highest emitted `(gop_id, frame_id)` as the offset base for the next
    /// `CapturePipeline` instance (call immediately before starting/restarting a pipeline).
    pub fn begin_pipeline_epoch(&mut self) {
        self.epoch_base_gop = self.emitted_max_gop;
        self.epoch_base_frame = self.emitted_max_frame;
    }

    /// Rewrites a pipeline-local `VideoFrameHeader` into strictly monotonic capture-loop
    /// coordinates and returns the mapped `(gop_id, frame_id)` for `StillFrameDebouncer`.
    pub fn map_video_header(&mut self, header: &mut VideoFrameHeader) -> (u32, u32) {
        let candidate_gop = header.gop_id.saturating_add(self.epoch_base_gop);
        let mapped_gop = if header.is_keyframe() {
            candidate_gop.max(self.emitted_max_gop.saturating_add(1))
        } else {
            candidate_gop.max(self.emitted_max_gop.max(1))
        };
        let mapped_frame = header
            .frame_id
            .saturating_add(self.epoch_base_frame)
            .max(self.emitted_max_frame.saturating_add(1));

        header.gop_id = mapped_gop;
        header.frame_id = mapped_frame;
        self.emitted_max_gop = self.emitted_max_gop.max(mapped_gop);
        self.emitted_max_frame = self.emitted_max_frame.max(mapped_frame);
        (mapped_gop, mapped_frame)
    }

    pub fn emitted_max(&self) -> (u32, u32) {
        (self.emitted_max_gop, self.emitted_max_frame)
    }
}

trait CapturePipelineOps {
    fn active_dimensions(&self) -> (u16, u16);
    fn active_codec(&self) -> VideoCodec;
    fn active_color_profile(&self) -> CaptureColorProfile;
    fn is_ten_bit(&self) -> bool;
    fn is_hardware_encoder(&self) -> bool;
    fn is_gpu_zero_copy(&self) -> bool;
    fn active_target_info(&self) -> (Option<String>, bool) {
        (None, false)
    }
    fn set_hide_cursor(&mut self, hide: bool);
    fn set_bitrate_kbps(&mut self, kbps: u32);
    fn poll_encoded_frame(&mut self, force_keyframe: bool) -> Result<Option<EncodedVideoFrame>>;
    fn poll_encoded_frame_with_wait_info(
        &mut self,
        force_keyframe: bool,
    ) -> Result<(Option<EncodedVideoFrame>, bool)> {
        self.poll_encoded_frame(force_keyframe).map(|f| (f, false))
    }
    fn poll_queued_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>>;
    fn capture_still_raw_into(
        &mut self,
        out_buf: &mut Vec<u8>,
    ) -> Result<Option<(u32, u32, usize, u32)>>;
    fn begin_still_readback(&mut self) -> Result<bool> {
        Ok(true)
    }
    fn poll_still_readback_into(&mut self, out_buf: &mut Vec<u8>) -> Result<StillReadbackPoll> {
        match self.capture_still_raw_into(out_buf)? {
            Some((w, h, stride, max_long_edge)) => {
                Ok(StillReadbackPoll::Ready(w, h, stride, max_long_edge))
            }
            None => Ok(StillReadbackPoll::NotAvailable),
        }
    }
    fn cancel_still_readback(&mut self) {}
}

impl CapturePipelineOps for CapturePipeline {
    fn active_dimensions(&self) -> (u16, u16) {
        CapturePipeline::active_dimensions(self)
    }
    fn active_codec(&self) -> VideoCodec {
        CapturePipeline::active_codec(self)
    }
    fn active_color_profile(&self) -> CaptureColorProfile {
        CapturePipeline::active_color_profile(self)
    }
    fn is_ten_bit(&self) -> bool {
        CapturePipeline::is_ten_bit(self)
    }
    fn is_hardware_encoder(&self) -> bool {
        CapturePipeline::is_hardware_encoder(self)
    }
    fn is_gpu_zero_copy(&self) -> bool {
        CapturePipeline::is_gpu_zero_copy(self)
    }
    fn active_target_info(&self) -> (Option<String>, bool) {
        CapturePipeline::active_target_info(self)
    }
    fn set_hide_cursor(&mut self, hide: bool) {
        CapturePipeline::set_hide_cursor(self, hide);
    }
    fn set_bitrate_kbps(&mut self, kbps: u32) {
        CapturePipeline::set_bitrate_kbps(self, kbps);
    }
    fn poll_encoded_frame(&mut self, force_keyframe: bool) -> Result<Option<EncodedVideoFrame>> {
        CapturePipeline::poll_encoded_frame(self, force_keyframe)
    }
    fn poll_encoded_frame_with_wait_info(
        &mut self,
        force_keyframe: bool,
    ) -> Result<(Option<EncodedVideoFrame>, bool)> {
        CapturePipeline::poll_encoded_frame_with_wait_info(self, force_keyframe)
    }
    fn poll_queued_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
        CapturePipeline::poll_queued_encoded_frame(self)
    }
    fn capture_still_raw_into(
        &mut self,
        out_buf: &mut Vec<u8>,
    ) -> Result<Option<(u32, u32, usize, u32)>> {
        CapturePipeline::capture_still_raw_into(self, out_buf)
    }
    fn begin_still_readback(&mut self) -> Result<bool> {
        CapturePipeline::begin_still_readback(self)
    }
    fn poll_still_readback_into(&mut self, out_buf: &mut Vec<u8>) -> Result<StillReadbackPoll> {
        CapturePipeline::poll_still_readback_into(self, out_buf)
    }
    fn cancel_still_readback(&mut self) {
        CapturePipeline::cancel_still_readback(self);
    }
}

pub fn spawn_capture_loop(
    config: CaptureConfig,
    control: Arc<CaptureControl>,
    tx: tokio::sync::mpsc::Sender<EncodedVideoFrame>,
) -> std::thread::JoinHandle<()> {
    spawn_capture_loop_with_still(config, CaptureExtras::default(), control, tx, None)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn run_capture_loop_with_factory<P, F>(
    config: CaptureConfig,
    extras: CaptureExtras,
    control: Arc<CaptureControl>,
    video_tx: tokio::sync::mpsc::Sender<EncodedVideoFrame>,
    still_tx: Option<tokio::sync::mpsc::Sender<EncodedStillFrame>>,
    still_idle_delay: std::time::Duration,
    recover_delay: std::time::Duration,
    start_pipeline: F,
) where
    P: CapturePipelineOps,
    F: FnMut(CaptureConfig, CaptureExtras) -> Result<P>,
{
    run_capture_loop_with_factory_and_events(
        config,
        extras,
        control,
        video_tx,
        still_tx,
        None,
        still_idle_delay,
        recover_delay,
        start_pipeline,
    );
}

#[allow(clippy::too_many_arguments)]
fn run_capture_loop_with_factory_and_events<P, F>(
    config: CaptureConfig,
    extras: CaptureExtras,
    control: Arc<CaptureControl>,
    video_tx: tokio::sync::mpsc::Sender<EncodedVideoFrame>,
    still_tx: Option<tokio::sync::mpsc::Sender<EncodedStillFrame>>,
    target_event_tx: Option<tokio::sync::mpsc::UnboundedSender<CaptureTargetEvent>>,
    still_idle_delay: std::time::Duration,
    recover_delay: std::time::Duration,
    mut start_pipeline: F,
) where
    P: CapturePipelineOps,
    F: FnMut(CaptureConfig, CaptureExtras) -> Result<P>,
{
    let _capture_priority_guard = crate::service::CaptureThreadPriorityGuard::enter();
    let pacer = HighResPacer::new();
    let mut still_worker = still_tx
        .as_ref()
        .map(|stx| still_worker::StillFrameWorker::spawn(stx.clone()));
    let mut active_config = config;
    let mut active_extras = extras;
    let mut sent_frames: u64 = 0;
    let mut sent_stills: u64 = 0;
    let mut start_failures: u32 = 0;
    let mut consecutive_reopens: u32 = 0;
    let mut last_kf_gen: u64 = 0;
    let mut id_tracker = MonotonicCaptureIdTracker::new();

    while !control.is_stopped() && !video_tx.is_closed() {
        if control.is_paused() {
            pacer.wait(CAPTURE_WARM_PAUSE_SLICE);
            continue;
        }

        id_tracker.begin_pipeline_epoch();
        let (allow_rebind, allow_fallback) = capture_target_fallback_stage(
            start_failures,
            active_config.prefer_virtual_display,
            active_extras.target_device_name.is_some(),
        );
        let mut attempt_extras = active_extras.clone();
        attempt_extras.allow_virtual_rebind = allow_rebind;
        attempt_extras.allow_physical_fallback = allow_fallback;
        attempt_extras.is_wan = Some(
            active_extras
                .is_wan
                .unwrap_or_else(|| control.is_wan() || session_wan_hint()),
        );
        let mut pipeline = match start_pipeline(active_config.clone(), attempt_extras) {
            Ok(p) => {
                if start_failures > 0 {
                    tracing::info!(
                        "[vela-win-capture] capture pipeline recovered after {start_failures} failed start attempt(s)"
                    );
                    start_failures = 0;
                }
                p
            }
            Err(err) => {
                if control.is_stopped() || video_tx.is_closed() {
                    break;
                }
                start_failures = start_failures.saturating_add(1);
                let retry_delay = capture_start_retry_delay(start_failures);
                if should_log_capture_retry(start_failures) {
                    tracing::warn!(
                        "[vela-win-capture] failed to start capture pipeline (attempt {start_failures}); retrying in {}ms: {err:#}",
                        retry_delay.as_millis()
                    );
                }
                sleep_interruptible(retry_delay, CAPTURE_RETRY_SLICE, || {
                    control.is_stopped() || video_tx.is_closed()
                });
                continue;
            }
        };

        let (ew, eh) = pipeline.active_dimensions();
        let (resolved_dev, resolved_is_virtual) = pipeline.active_target_info();
        if active_config.prefer_virtual_display
            && (allow_rebind || allow_fallback)
            && resolved_dev.is_some()
        {
            if !resolved_is_virtual {
                tracing::warn!(
                    "[vela-win-capture] virtual display unavailable after bounded retries; fell back cleanly to physical display {:?} ({}x{})",
                    resolved_dev,
                    ew,
                    eh
                );
                active_config.prefer_virtual_display = false;
                active_extras.target_device_name = resolved_dev.clone();
                if let Some(tx) = target_event_tx.as_ref() {
                    let _ = tx.send(CaptureTargetEvent::FallbackPhysical {
                        device_name: resolved_dev,
                        width: ew,
                        height: eh,
                        reason: "virtual display became unavailable during capture recovery"
                            .to_string(),
                    });
                }
            } else if let Some(ref dev) = resolved_dev
                && active_extras
                    .target_device_name
                    .as_deref()
                    .is_none_or(|prev| !prev.eq_ignore_ascii_case(dev))
            {
                tracing::info!(
                    "[vela-win-capture] rebound capture target to live virtual display '{}' ({}x{})",
                    dev,
                    ew,
                    eh
                );
                active_extras.target_device_name = Some(dev.clone());
                if let Some(tx) = target_event_tx.as_ref() {
                    let _ = tx.send(CaptureTargetEvent::ReboundVirtual {
                        device_name: dev.clone(),
                        width: ew,
                        height: eh,
                    });
                }
            }
        }
        tracing::info!(
            "[vela-win-capture] started {}x{} codec={:?} profile={} ten_bit={} hw={} gpu_zero_copy={} still_overlay={} target_fps={}",
            ew,
            eh,
            pipeline.active_codec(),
            pipeline.active_color_profile().label(),
            pipeline.is_ten_bit(),
            pipeline.is_hardware_encoder(),
            pipeline.is_gpu_zero_copy(),
            still_tx.is_some()
                && should_allow_idle_still_overlay(
                    control.is_still_overlay_enabled(),
                    pipeline.active_color_profile().is_hdr_pq(),
                    control.is_wan(),
                    control.target_bitrate_kbps(),
                ),
            control.target_fps()
        );

        let mut last_hide_cursor = active_config.hide_cursor;
        let mut last_bitrate_kbps = active_config.bitrate_kbps;
        let mut last_bitrate_update_at: Option<std::time::Instant> = None;
        let mut last_ingress_skip_counted_at: Option<std::time::Instant> = None;
        let mut stats_window_start = std::time::Instant::now();
        let mut stats_frames: u64 = 0;
        let mut info_stats_window_start = std::time::Instant::now();
        let mut info_stats_frames: u64 = 0;
        let mut info_encode_us_sum: u64 = 0;
        let mut info_encode_us_max: u64 = 0;
        let mut info_keyframes: u64 = 0;
        let mut info_forced_keyframes: u64 = 0;
        let mut info_max_frame_bytes: usize = 0;
        let mut info_dropped_disp: u64 = 0;
        let mut info_dropped_ref: u64 = 0;
        let mut still_debouncer = StillFrameDebouncer::with_delay(still_idle_delay);
        let mut pending_still_readback: Option<(u32, u32, std::time::Instant, u32)> = None;
        let mut consecutive_errors: u32 = 0;
        let mut needs_recovery = false;
        let mut was_paused = false;
        let mut resume_force_kf = false;
        let mut next_frame_deadline = std::time::Instant::now();
        let mut waited_since_last_emit = false;
        let mut last_encoded_at: Option<std::time::Instant> = None;

        while !control.is_stopped() && !video_tx.is_closed() {
            if control.is_paused() {
                if pending_still_readback.take().is_some() {
                    pipeline.cancel_still_readback();
                }
                was_paused = true;
                pacer.wait(CAPTURE_WARM_PAUSE_SLICE);
                continue;
            }
            if was_paused {
                was_paused = false;
                resume_force_kf = true;
                next_frame_deadline = std::time::Instant::now();
                waited_since_last_emit = false;
                last_encoded_at = None;
                stats_window_start = std::time::Instant::now();
                stats_frames = 0;
                info_stats_window_start = std::time::Instant::now();
                info_stats_frames = 0;
                info_encode_us_sum = 0;
                info_encode_us_max = 0;
                info_keyframes = 0;
                info_forced_keyframes = 0;
                info_max_frame_bytes = 0;
                info_dropped_disp = 0;
                info_dropped_ref = 0;
            }

            let target_fps = control.target_fps();
            let frame_budget = std::time::Duration::from_micros(1_000_000 / u64::from(target_fps));
            let tick_now = std::time::Instant::now();
            let max_deadline = tick_now + frame_budget;
            // Only clamp downward when target_fps increases (shrinking frame_budget). Never
            // pre-push `next_frame_deadline` forward before acquiring a frame: doing so after a
            // DXGI `AcquireNextFrame(8ms)` timeout pre-charges up to a full `frame_budget` dead
            // sleep onto the next 60Hz / variable-FPS frame.
            if next_frame_deadline > max_deadline {
                next_frame_deadline = max_deadline;
            }

            let hide_cursor = control.hide_cursor();
            if hide_cursor != last_hide_cursor {
                pipeline.set_hide_cursor(hide_cursor);
                last_hide_cursor = hide_cursor;
            }

            let desired_kbps = control.target_bitrate_kbps();
            let since_last_br = last_bitrate_update_at.map_or(std::time::Duration::MAX, |prev| {
                tick_now.saturating_duration_since(prev)
            });
            if should_apply_dynamic_bitrate_update_timed(
                last_bitrate_kbps,
                desired_kbps,
                since_last_br,
            ) {
                pipeline.set_bitrate_kbps(desired_kbps);
                last_bitrate_kbps = desired_kbps;
                last_bitrate_update_at = Some(tick_now);
            }

            let cur_kf_gen = control.keyframe_generation();
            let force_kf = (cur_kf_gen != last_kf_gen) || resume_force_kf;

            let pacer_delay_ms = control.pacer_queue_delay_ms();
            let since_last_encoded = last_encoded_at.map_or(std::time::Duration::MAX, |prev| {
                tick_now.saturating_duration_since(prev)
            });
            if should_skip_capture_ingress_for_pacer_for_fps(
                pacer_delay_ms,
                force_kf,
                since_last_encoded,
                target_fps,
            ) {
                // Never leave a Phase 1 still staging readback wedged while ingress skips.
                if pending_still_readback.take().is_some() {
                    pipeline.cancel_still_readback();
                }
                // Drain any already-encoded / ready MFT outputs non-blockingly so skipping raw
                // capture ingress never starves or backs up a pipelined Async MFT.
                let mut skip_channel_closed = false;
                while let Ok(Some(mut frame)) = pipeline.poll_queued_encoded_frame() {
                    let frame_encoded_now = std::time::Instant::now();
                    let (mapped_gop, mapped_frame) = id_tracker.map_video_header(&mut frame.header);
                    still_debouncer.on_motion_frame(mapped_gop, mapped_frame, frame_encoded_now);
                    sent_frames += 1;
                    stats_frames += 1;
                    info_stats_frames += 1;
                    info_encode_us_sum = info_encode_us_sum.saturating_add(frame.encode_us);
                    info_encode_us_max = info_encode_us_max.max(frame.encode_us);
                    if frame.header.is_keyframe() {
                        info_keyframes += 1;
                    }
                    info_max_frame_bytes = info_max_frame_bytes.max(frame.payload.len());
                    match try_enqueue_capture_frame(
                        &video_tx,
                        &control,
                        frame,
                        std::time::Duration::from_millis(16),
                    ) {
                        CaptureEnqueueOutcome::Sent => {
                            last_encoded_at = Some(frame_encoded_now);
                        }
                        CaptureEnqueueOutcome::DroppedDisposable => {
                            control.record_dropped_disposable();
                            info_dropped_disp += 1;
                        }
                        CaptureEnqueueOutcome::DroppedReferenceNeedsIdr => {
                            control.record_dropped_reference();
                            info_dropped_ref += 1;
                            resume_force_kf = true;
                        }
                        CaptureEnqueueOutcome::InterruptedByControl => {
                            resume_force_kf = true;
                            break;
                        }
                        CaptureEnqueueOutcome::ChannelClosed => {
                            skip_channel_closed = true;
                            break;
                        }
                    }
                }
                if skip_channel_closed {
                    break;
                }
                if resume_force_kf {
                    continue;
                }
                if last_ingress_skip_counted_at
                    .is_none_or(|prev| tick_now.saturating_duration_since(prev) >= frame_budget)
                {
                    control.record_dropped_disposable();
                    info_dropped_disp += 1;
                    last_ingress_skip_counted_at = Some(tick_now);
                }
                let skip_slice = frame_budget.min(std::time::Duration::from_millis(8));
                pacer.wait(skip_slice);
                continue;
            }
            last_ingress_skip_counted_at = None;

            let mut first_frame_timing: Option<(
                std::time::Instant,
                u64,
                Option<std::time::Instant>,
            )> = None;
            let mut waited_in_kernel_empty = false;
            let mut had_error = false;
            match pipeline.poll_encoded_frame_with_wait_info(force_kf) {
                Ok((Some(first_frame), _)) => {
                    if pending_still_readback.take().is_some() {
                        pipeline.cancel_still_readback();
                    }
                    let encoded_now = std::time::Instant::now();
                    first_frame_timing =
                        Some((encoded_now, first_frame.encode_us, first_frame.acquired_at));
                    consecutive_errors = 0;
                    consecutive_reopens = 0;
                    let mut next_ready = Some(first_frame);
                    let mut pending_forced_kf = force_kf;
                    let mut channel_closed = false;
                    while let Some(mut frame) = next_ready {
                        let frame_encoded_now = std::time::Instant::now();
                        let frame_encode_us = frame.encode_us;
                        let frame_acquired_hint = frame.acquired_at;
                        let frame_was_forced_kf = pending_forced_kf && frame.header.is_keyframe();
                        if frame_was_forced_kf {
                            last_kf_gen = cur_kf_gen;
                            resume_force_kf = false;
                            pending_forced_kf = false;
                        }
                        let (mapped_gop, mapped_frame) =
                            id_tracker.map_video_header(&mut frame.header);
                        still_debouncer.on_motion_frame(
                            mapped_gop,
                            mapped_frame,
                            frame_encoded_now,
                        );
                        sent_frames += 1;
                        stats_frames += 1;
                        info_stats_frames += 1;
                        info_encode_us_sum = info_encode_us_sum.saturating_add(frame_encode_us);
                        info_encode_us_max = info_encode_us_max.max(frame_encode_us);
                        if frame.header.is_keyframe() {
                            info_keyframes += 1;
                            if frame_was_forced_kf {
                                info_forced_keyframes += 1;
                            }
                        }
                        info_max_frame_bytes = info_max_frame_bytes.max(frame.payload.len());
                        if sent_frames == 1 {
                            tracing::info!(
                                "[vela-win-capture] first frame emitted: gop={} id={} keyframe={} ten_bit={} encode_us={} bytes={}",
                                frame.header.gop_id,
                                frame.header.frame_id,
                                frame.header.is_keyframe(),
                                frame.header.is_ten_bit(),
                                frame_encode_us,
                                frame.payload.len()
                            );
                        }
                        match try_enqueue_capture_frame(
                            &video_tx,
                            &control,
                            frame,
                            std::time::Duration::from_millis(16),
                        ) {
                            CaptureEnqueueOutcome::Sent => {
                                last_encoded_at = Some(frame_encoded_now);
                                first_frame_timing =
                                    Some((frame_encoded_now, frame_encode_us, frame_acquired_hint));
                            }
                            CaptureEnqueueOutcome::DroppedDisposable => {
                                control.record_dropped_disposable();
                                info_dropped_disp += 1;
                            }
                            CaptureEnqueueOutcome::DroppedReferenceNeedsIdr => {
                                control.record_dropped_reference();
                                info_dropped_ref += 1;
                                resume_force_kf = true;
                            }
                            CaptureEnqueueOutcome::InterruptedByControl => {
                                resume_force_kf = true;
                                break;
                            }
                            CaptureEnqueueOutcome::ChannelClosed => {
                                channel_closed = true;
                                break;
                            }
                        }
                        next_ready = pipeline.poll_queued_encoded_frame().ok().flatten();
                    }
                    if channel_closed {
                        break;
                    }
                }
                Ok((None, waited_in_kernel)) => {
                    waited_in_kernel_empty = waited_in_kernel;
                    // Never clear `consecutive_errors` on an empty poll: otherwise an intermittent
                    // WGC ContentSize mismatch on a mostly-idle rotated display resets to 0 before
                    // hitting the recovery threshold and freezes permanently.
                    let still_allowed = should_allow_idle_still_overlay(
                        control.is_still_overlay_enabled(),
                        pipeline.active_color_profile().is_hdr_pq(),
                        control.is_wan(),
                        control.target_bitrate_kbps(),
                    );
                    if !still_allowed {
                        if pending_still_readback.take().is_some() {
                            pipeline.cancel_still_readback();
                        }
                    } else if let Some(worker) = still_worker.as_ref()
                        && let Some(stx) = still_tx.as_ref()
                        && !stx.is_closed()
                        && !worker.is_busy()
                    {
                        if let Some((gop_id, frame_id, started_at, pending_polls)) =
                            pending_still_readback
                        {
                            // Phase 2: non-blocking DO_NOT_WAIT poll of the staging texture.
                            let mut buf = worker.acquire_buffer();
                            match pipeline.poll_still_readback_into(&mut buf) {
                                Ok(StillReadbackPoll::Ready(w, h, stride, max_long_edge)) => {
                                    pending_still_readback = None;
                                    let is_wan = still_worker::should_use_wan_still_jpeg(
                                        control.is_wan(),
                                        control.target_bitrate_kbps(),
                                    );
                                    let job = StillEncodeJob {
                                        gop_id,
                                        frame_id,
                                        width: w,
                                        height: h,
                                        stride,
                                        max_long_edge,
                                        is_wan,
                                        bgra: buf,
                                    };
                                    match worker.try_submit(job) {
                                        Ok(()) => {
                                            still_debouncer.mark_emitted(gop_id, frame_id);
                                            sent_stills += 1;
                                        }
                                        Err(rejected) => {
                                            worker.recycle_buffer(rejected.bgra);
                                        }
                                    }
                                }
                                Ok(StillReadbackPoll::Pending) => {
                                    // GPU still drawing — 0.0ms stall; retry up to bounded cap.
                                    worker.recycle_buffer(buf);
                                    let next_polls = pending_polls.saturating_add(1);
                                    if next_polls >= STILL_READBACK_MAX_PENDING_POLLS
                                        || started_at.elapsed() >= STILL_READBACK_POLL_TIMEOUT
                                    {
                                        pending_still_readback = None;
                                        pipeline.cancel_still_readback();
                                        still_debouncer.mark_emitted(gop_id, frame_id);
                                        tracing::debug!(
                                            "[vela-win-capture] cancelled wedged still readback after {} polls ({}ms)",
                                            next_polls,
                                            started_at.elapsed().as_millis()
                                        );
                                    } else {
                                        pending_still_readback =
                                            Some((gop_id, frame_id, started_at, next_polls));
                                    }
                                }
                                Ok(StillReadbackPoll::NotAvailable) => {
                                    worker.recycle_buffer(buf);
                                    pending_still_readback = None;
                                }
                                Err(err) => {
                                    worker.recycle_buffer(buf);
                                    pending_still_readback = None;
                                    tracing::debug!(
                                        "[vela-win-capture] still BGRA readback poll skipped: {err:#}"
                                    );
                                }
                            }
                        } else if let Some((gop_id, frame_id)) =
                            still_debouncer.peek_due_still(std::time::Instant::now())
                        {
                            // Phase 1: issue non-blocking GPU scale + CopyResource + Flush into staging.
                            match pipeline.begin_still_readback() {
                                Ok(true) => {
                                    pending_still_readback =
                                        Some((gop_id, frame_id, std::time::Instant::now(), 0));
                                }
                                Ok(false) => {}
                                Err(err) => {
                                    tracing::debug!(
                                        "[vela-win-capture] still BGRA readback begin skipped: {err:#}"
                                    );
                                }
                            }
                        }
                    }
                }
                Err(err) => {
                    had_error = true;
                    consecutive_errors = consecutive_errors.saturating_add(1);
                    if is_immediate_pipeline_reopen_error(&err)
                        || should_restart_pipeline_after_error(consecutive_errors)
                    {
                        consecutive_reopens = consecutive_reopens.saturating_add(1);
                        let reopen_delay =
                            capture_recover_delay(consecutive_reopens, recover_delay);
                        tracing::warn!(
                            "[vela-win-capture] recycling pipeline after error (consecutive={consecutive_errors}, reopen=#{consecutive_reopens}) in {}ms: {err:#}",
                            reopen_delay.as_millis()
                        );
                        last_kf_gen = 0;
                        needs_recovery = true;
                        break;
                    }
                    tracing::warn!(
                        "[vela-win-capture] frame error ({consecutive_errors}/{CAPTURE_CONSECUTIVE_ERROR_THRESHOLD}): {err:#}"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }

            if stats_window_start.elapsed() >= std::time::Duration::from_secs(5) {
                if stats_frames > 0 {
                    let secs = stats_window_start.elapsed().as_secs_f64();
                    let measured_fps = stats_frames as f64 / secs;
                    control.set_measured_fps(measured_fps);
                    tracing::debug!(
                        "[vela-win-capture] {:.1} fps (target={} bitrate={}kbps total={} stills={})",
                        measured_fps,
                        target_fps,
                        last_bitrate_kbps,
                        sent_frames,
                        sent_stills
                    );
                }
                stats_window_start = std::time::Instant::now();
                stats_frames = 0;
            }

            if info_stats_window_start.elapsed() >= std::time::Duration::from_secs(10) {
                if info_stats_frames > 0 {
                    let secs = info_stats_window_start.elapsed().as_secs_f64();
                    let measured_fps = info_stats_frames as f64 / secs;
                    let enc_avg_us = info_encode_us_sum / info_stats_frames;
                    tracing::info!(
                        "[vela-win-capture] {:.1} fps (target={} bitrate={}kbps enc_avg={}us enc_max={}us kf={}(req={}) max_kb={} drops=disp:{}/ref:{} total={} stills={})",
                        measured_fps,
                        target_fps,
                        last_bitrate_kbps,
                        enc_avg_us,
                        info_encode_us_max,
                        info_keyframes,
                        info_forced_keyframes,
                        info_max_frame_bytes / 1024,
                        info_dropped_disp,
                        info_dropped_ref,
                        sent_frames,
                        sent_stills
                    );
                }
                info_stats_window_start = std::time::Instant::now();
                info_stats_frames = 0;
                info_encode_us_sum = 0;
                info_encode_us_max = 0;
                info_keyframes = 0;
                info_forced_keyframes = 0;
                info_max_frame_bytes = 0;
                info_dropped_disp = 0;
                info_dropped_ref = 0;
            }

            if let Some((first_emit_done, first_encode_us, first_acquired_hint)) =
                first_frame_timing
            {
                let frame_acquired_at = resolve_frame_pacing_anchor(
                    tick_now,
                    first_emit_done,
                    first_encode_us,
                    first_acquired_hint,
                );
                let acquire_wait = frame_acquired_at.saturating_duration_since(tick_now);
                let waited_for_frame =
                    waited_since_last_emit || acquire_wait > std::time::Duration::from_millis(1);
                waited_since_last_emit = false;
                next_frame_deadline = advance_deadline_after_frame_emit(
                    next_frame_deadline,
                    frame_acquired_at,
                    frame_budget,
                    waited_for_frame,
                );
                // Strictly pace emitted frames to `target_fps` in `<= 8ms` interruptible slices
                // so high-refresh displays (e.g. 144Hz streaming at 60fps) maintain exact cadence
                // with zero drift while staying responsive to stop/pause/keyframe requests.
                while !control.is_stopped()
                    && !control.is_paused()
                    && !video_tx.is_closed()
                    && control.keyframe_generation() == last_kf_gen
                    && !resume_force_kf
                {
                    let now = std::time::Instant::now();
                    let Some(remain) = next_frame_deadline.checked_duration_since(now) else {
                        break;
                    };
                    if remain.is_zero() {
                        break;
                    }
                    pacer.wait(remain.min(std::time::Duration::from_millis(8)));
                }
            } else if waited_in_kernel_empty {
                // DXGI `AcquireNextFrame(wait_ms > 0)` already waited on the WDDM present event
                // and timed out: never add a redundant blind sleep and never push
                // `next_frame_deadline` forward onto the upcoming frame.
                waited_since_last_emit = true;
            } else if had_error {
                waited_since_last_emit = true;
                next_frame_deadline = std::time::Instant::now();
            } else {
                // Non-blocking source (WGC/GDI or DXGI `wait_ms == 0`) returned `Ok(None)`:
                // sleep a short bounded slice so idle polling never spins CPU without stalling
                // arrival of the next desktop frame.
                waited_since_last_emit = true;
                let idle_slice = (frame_budget / 2).min(std::time::Duration::from_millis(4));
                pacer.wait(idle_slice);
            }
        }

        drop(pipeline);
        if needs_recovery && !control.is_stopped() && !video_tx.is_closed() {
            let reopen_delay = capture_recover_delay(consecutive_reopens, recover_delay);
            sleep_interruptible(reopen_delay, CAPTURE_RETRY_SLICE, || {
                control.is_stopped() || video_tx.is_closed()
            });
        }
    }

    if let Some(mut worker) = still_worker.take() {
        worker.stop();
    }
    tracing::info!(
        "[vela-win-capture] stopped cleanly after {sent_frames} frames ({sent_stills} stills)"
    );
}

pub fn spawn_capture_loop_with_still(
    config: CaptureConfig,
    extras: CaptureExtras,
    control: Arc<CaptureControl>,
    video_tx: tokio::sync::mpsc::Sender<EncodedVideoFrame>,
    still_tx: Option<tokio::sync::mpsc::Sender<EncodedStillFrame>>,
) -> std::thread::JoinHandle<()> {
    spawn_capture_loop_with_events(config, extras, control, video_tx, still_tx, None)
}

pub fn spawn_capture_loop_with_events(
    config: CaptureConfig,
    extras: CaptureExtras,
    control: Arc<CaptureControl>,
    video_tx: tokio::sync::mpsc::Sender<EncodedVideoFrame>,
    still_tx: Option<tokio::sync::mpsc::Sender<EncodedStillFrame>>,
    target_event_tx: Option<tokio::sync::mpsc::UnboundedSender<CaptureTargetEvent>>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("vela-win-capture".to_string())
        .spawn(move || {
            #[cfg(windows)]
            unsafe {
                let _ = windows::Win32::System::Threading::SetThreadPriority(
                    windows::Win32::System::Threading::GetCurrentThread(),
                    windows::Win32::System::Threading::THREAD_PRIORITY_HIGHEST,
                );
            }
            let stop_ctrl = Arc::clone(&control);
            run_capture_loop_with_factory_and_events(
                config,
                extras,
                control,
                video_tx,
                still_tx,
                target_event_tx,
                still_worker::STILL_IDLE_DELAY,
                CAPTURE_RECOVER_DELAY,
                move |cfg, ext| {
                    CapturePipeline::start_with_extras_and_stop(
                        cfg,
                        ext,
                        Some(stop_ctrl.stop_flag()),
                    )
                },
            );
        })
        .expect("spawn vela-win-capture thread")
}

#[cfg(windows)]
mod windows_pipeline {
    use super::gpu_yuv::win32::{GpuBgraScaler, GpuYuvConverter};
    use super::gpu_yuv::{
        CaptureColorProfile, bgra_to_nv12_bt709_studio, wants_fp16_surface_capture,
    };
    use super::mf_encoder::win32::{MfEncoderSession, ensure_mf_platform_started};
    use super::mf_encoder::{
        ASYNC_MFT_IDLE_DRAIN_WAIT_MS, apply_video_color_flags, make_video_header,
    };
    use super::sources::DirtyRect;
    use super::sources::win32::{
        AcquireTextureOutcome, CaptureSource, open_capture_source,
        resolve_target_hmonitor_with_rebind,
    };
    use super::still_worker;
    use super::{
        CaptureConfig, CaptureExtras, EncodedVideoFrame, StillReadbackPoll,
        compute_encode_dimensions, compute_snapshot_dimensions, fallback_mft_encode_dimensions,
    };
    use anyhow::{Context, Result, anyhow};
    use bytes::Bytes;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use vela_protocol::VideoCodec;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ,
        D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Device,
        ID3D11DeviceContext, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
    };
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFOEXW};
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;
    use windows::core::Interface;

    /// Serializes `WgcMfPipeline::start` and `WgcMfPipeline::drop` across worker threads (zero
    /// lock tax during steady-state frame capture) so a detached teardown can never overlap with
    /// a newly spawned NVENC/DXGI pipeline initialization.
    static PIPELINE_LIFECYCLE_LOCK: Mutex<()> = Mutex::new(());

    /// Live D3D11 capture snapshot anchor allowing `capture_display_jpeg_in_memory` to scale on
    /// GPU via [`GpuBgraScaler`] BEFORE PCIe readback while capture is active (falling back to GDI
    /// cleanly when idle or targeting a different monitor).
    struct ActiveGpuSnapshotAnchor {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        monitor_bounds: (i32, i32, i32, i32),
        latest_tex: Option<ID3D11Texture2D>,
    }
    // SAFETY: `ID3D11Device`/`ID3D11DeviceContext` are created with `SetMultithreadProtected(true)`
    // in `create_d3d11_device*`, and `ID3D11Texture2D` is a ref-counted COM interface protected by
    // the same multithread device lock.
    unsafe impl Send for ActiveGpuSnapshotAnchor {}

    static ACTIVE_GPU_SNAPSHOT: Mutex<Option<ActiveGpuSnapshotAnchor>> = Mutex::new(None);

    pub(crate) fn try_capture_display_gpu_scaled_bgra_win32(
        monitor_bounds: (i32, i32, i32, i32),
        max_width: u16,
    ) -> Option<(u32, u32, Vec<u8>)> {
        let (device, context, src_tex) = {
            let guard = ACTIVE_GPU_SNAPSHOT.try_lock().ok()?;
            let anchor = guard.as_ref()?;
            if anchor.monitor_bounds != monitor_bounds {
                return None;
            }
            let tex = anchor.latest_tex.as_ref()?.clone();
            (anchor.device.clone(), anchor.context.clone(), tex)
        };

        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src_tex.GetDesc(&mut desc) };
        if desc.Width < 16 || desc.Height < 16 {
            return None;
        }
        let src_is_fp16 = desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
        let (dst_w, dst_h) = compute_snapshot_dimensions(desc.Width, desc.Height, max_width);
        let dst_w_u32 = u32::from(dst_w);
        let dst_h_u32 = u32::from(dst_h);

        let scaled_tex = if src_is_fp16
            || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
            || dst_w_u32 < desc.Width
            || dst_h_u32 < desc.Height
        {
            let mut scaler = GpuBgraScaler::create(
                &device,
                &context,
                desc.Width,
                desc.Height,
                dst_w_u32,
                dst_h_u32,
                src_is_fp16,
            )
            .ok()?;
            scaler.scale(&src_tex).ok()?
        } else {
            src_tex
        };

        let mut sdesc = D3D11_TEXTURE2D_DESC::default();
        unsafe { scaled_tex.GetDesc(&mut sdesc) };
        sdesc.Usage = D3D11_USAGE_STAGING;
        sdesc.BindFlags = 0;
        sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        sdesc.MiscFlags = 0;
        let mut staging_opt: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&sdesc, None, Some(&mut staging_opt)) }.ok()?;
        let staging = staging_opt?;

        unsafe { context.CopyResource(&staging, &scaled_tex) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.ok()?;
        let row_pitch = mapped.RowPitch as usize;
        let out_w = sdesc.Width as usize;
        let out_h = sdesc.Height as usize;
        let dst_stride = out_w * 4;
        let mut bgra = vec![0u8; dst_stride.saturating_mul(out_h)];
        if !mapped.pData.is_null() {
            let src_slice = unsafe {
                std::slice::from_raw_parts(
                    mapped.pData.cast::<u8>(),
                    row_pitch.saturating_mul(out_h),
                )
            };
            for y in 0..out_h {
                let s0 = y * row_pitch;
                let d0 = y * dst_stride;
                bgra[d0..d0 + dst_stride].copy_from_slice(&src_slice[s0..s0 + dst_stride]);
            }
        }
        unsafe { context.Unmap(&staging, 0) };
        for px in bgra.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Some((sdesc.Width, sdesc.Height, bgra))
    }

    #[derive(Clone, Copy, Debug)]
    struct PendingStillStaging {
        width: u32,
        height: u32,
        target_cap: u32,
        is_gdi: bool,
    }

    /// Holds every COM, WinRT/WGC, D3D11, DXGI, and Media Foundation object inside an explicit
    /// inner struct so `WgcMfPipeline::drop` releases ALL interfaces cleanly BEFORE invoking
    /// `MFShutdown()` and `CoUninitialize()`.
    struct WgcMfResources {
        encoder: MfEncoderSession,
        still_scaler: Option<GpuBgraScaler>,
        staging_yuv: Option<ID3D11Texture2D>,
        staging_bgra: Option<ID3D11Texture2D>,
        still_staging_bgra: Option<ID3D11Texture2D>,
        pending_still: Option<PendingStillStaging>,
        source: CaptureSource,
        context: ID3D11DeviceContext,
        device: ID3D11Device,
    }

    pub struct WgcMfPipeline {
        resources: Option<WgcMfResources>,
        pub is_hw_encoder: bool,
        pub dxgi_zero_copy: bool,
        pub color_profile: CaptureColorProfile,
        yuv_buf: Vec<u8>,
        has_valid_frame: bool,
        pub enc_width: u16,
        pub enc_height: u16,
        pub codec: VideoCodec,
        pub resolved_device_name: Option<String>,
        pub resolved_is_virtual: bool,
        started_at: Instant,
        gop_id: u32,
        frame_id: u32,
        com_initialized: bool,
    }

    impl WgcMfPipeline {
        pub fn start_with_stop(
            config: CaptureConfig,
            extras: CaptureExtras,
            stop_flag: Option<&AtomicBool>,
        ) -> Result<Self> {
            super::run_with_lifecycle_lock_if_not_stopped(
                &PIPELINE_LIFECYCLE_LOCK,
                stop_flag,
                || {
                    let is_stopped = || stop_flag.is_some_and(|f| f.load(Ordering::Relaxed));
                    let is_system = crate::service::is_running_as_system();
                    super::ensure_capture_thread_desktop_for_start(
                        is_system,
                        crate::lock_screen::switch_current_thread_to_input_desktop_result,
                    )?;
                    let com_initialized =
                        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
                    struct ShutdownGuard {
                        com_initialized: bool,
                    }
                    impl Drop for ShutdownGuard {
                        fn drop(&mut self) {
                            unsafe {
                                if self.com_initialized {
                                    CoUninitialize();
                                }
                            }
                        }
                    }
                    let mut shutdown_guard = ShutdownGuard { com_initialized };

                    if is_stopped() {
                        anyhow::bail!("capture stopped before resolving capture monitor");
                    }

                    let (hmonitor, resolved_device_name, resolved_is_virtual) =
                        resolve_target_hmonitor_with_rebind(
                            config.prefer_virtual_display,
                            extras.target_device_name.as_deref(),
                            extras.allow_virtual_rebind,
                            extras.allow_physical_fallback,
                        )
                        .ok_or_else(|| anyhow!("no active target monitor found for capture"))?;

                    if is_stopped() {
                        anyhow::bail!("capture stopped before open_capture_source");
                    }

                    let want_fp16 =
                        wants_fp16_surface_capture(config.codec, extras.color_mode, false);
                    let opened = open_capture_source(
                        hmonitor,
                        is_system,
                        config.hide_cursor,
                        want_fp16,
                    )
                    .context(
                        "WGC/DXGI capture start failed (if this Windows host is in a disconnected RDP session 'WinDisc', re-attach the desktop/console or install an IddCx Virtual Display Driver)",
                    )?;
                    let monitor_bounds = {
                        let mut mi = MONITORINFOEXW::default();
                        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
                        if unsafe {
                            GetMonitorInfoW(hmonitor, &mut mi.monitorInfo as *mut _ as *mut _)
                                .as_bool()
                        } {
                            let r = mi.monitorInfo.rcMonitor;
                            (
                                r.left,
                                r.top,
                                (r.right - r.left).max(2),
                                (r.bottom - r.top).max(2),
                            )
                        } else {
                            (0, 0, i32::from(opened.mon_w), i32::from(opened.mon_h))
                        }
                    };

                    if is_stopped() {
                        anyhow::bail!("capture stopped before MfEncoderSession::open");
                    }

                    let (mut enc_width, mut enc_height) = compute_encode_dimensions(
                        opened.mon_w,
                        opened.mon_h,
                        config.width,
                        config.height,
                    );

                    ensure_mf_platform_started()?;

                    let fps = u32::from(config.fps.clamp(15, 120));
                    let bitrate_bps = config.bitrate_kbps.saturating_mul(1000).max(500_000);
                    let is_wan = extras.is_wan.unwrap_or(false);
                    let encoder = match MfEncoderSession::open(
                        &opened.device,
                        &opened.context,
                        u32::from(opened.mon_w),
                        u32::from(opened.mon_h),
                        enc_width,
                        enc_height,
                        fps,
                        bitrate_bps,
                        config.codec,
                        extras.color_mode,
                        opened.desktop_is_hdr,
                        opened.is_fp16,
                        is_wan,
                        stop_flag,
                    ) {
                        Ok(enc) => enc,
                        Err(first_err) => {
                            if is_stopped() {
                                return Err(first_err);
                            }
                            if let Some((fb_w, fb_h)) =
                                fallback_mft_encode_dimensions(enc_width, enc_height)
                            {
                                tracing::warn!(
                                    "[vela-win-capture] MfEncoderSession::open rejected {}x{} ({first_err:#}); retrying aspect-preserving fallback {}x{}",
                                    enc_width,
                                    enc_height,
                                    fb_w,
                                    fb_h
                                );
                                enc_width = fb_w;
                                enc_height = fb_h;
                                MfEncoderSession::open(
                                    &opened.device,
                                    &opened.context,
                                    u32::from(opened.mon_w),
                                    u32::from(opened.mon_h),
                                    enc_width,
                                    enc_height,
                                    fps,
                                    bitrate_bps,
                                    config.codec,
                                    extras.color_mode,
                                    opened.desktop_is_hdr,
                                    opened.is_fp16,
                                    is_wan,
                                    stop_flag,
                                )?
                            } else {
                                return Err(first_err);
                            }
                        }
                    };

                    let is_hw_encoder = encoder.is_hw_encoder;
                    let dxgi_zero_copy = encoder.dxgi_zero_copy;
                    let color_profile = encoder.color_profile;
                    let active_codec = encoder.codec;

                    if let Ok(mut slot) = ACTIVE_GPU_SNAPSHOT.lock() {
                        *slot = Some(ActiveGpuSnapshotAnchor {
                            device: opened.device.clone(),
                            context: opened.context.clone(),
                            monitor_bounds,
                            latest_tex: None,
                        });
                    }

                    let resources = WgcMfResources {
                        encoder,
                        still_scaler: None,
                        staging_yuv: None,
                        staging_bgra: None,
                        still_staging_bgra: None,
                        pending_still: None,
                        source: opened.source,
                        context: opened.context,
                        device: opened.device,
                    };

                    let com_initialized = shutdown_guard.com_initialized;
                    shutdown_guard.com_initialized = false;

                    Ok(Self {
                        resources: Some(resources),
                        is_hw_encoder,
                        dxgi_zero_copy,
                        color_profile,
                        yuv_buf: Vec::new(),
                        has_valid_frame: false,
                        enc_width,
                        enc_height,
                        codec: active_codec,
                        resolved_device_name,
                        resolved_is_virtual,
                        started_at: Instant::now(),
                        gop_id: 0,
                        frame_id: 0,
                        com_initialized,
                    })
                },
            )
        }

        fn res_mut(&mut self) -> Result<&mut WgcMfResources> {
            self.resources
                .as_mut()
                .ok_or_else(|| anyhow!("WgcMfPipeline resources already released"))
        }

        pub fn set_hide_cursor(&mut self, hide: bool) {
            if let Some(res) = self.resources.as_mut() {
                res.source.set_hide_cursor(hide);
            }
        }

        pub fn set_bitrate_kbps(&mut self, kbps: u32) {
            if let Some(res) = self.resources.as_ref() {
                res.encoder.set_bitrate_kbps(kbps);
            }
        }

        fn convert_src_texture(
            &mut self,
            src_tex: &ID3D11Texture2D,
            dirty_union: Option<DirtyRect>,
        ) -> Result<()> {
            if let Ok(mut slot) = ACTIVE_GPU_SNAPSHOT.try_lock()
                && let Some(anchor) = slot.as_mut()
            {
                anchor.latest_tex = Some(src_tex.clone());
            }
            let dxgi_zero_copy = self.dxgi_zero_copy;
            let (readback_info, need_cpu_fallback) = {
                let res = self.res_mut()?;
                let mut rebuilt_conv = false;
                let out = if let Some(conv) = &mut res.encoder.gpu_conv {
                    let mut desc = D3D11_TEXTURE2D_DESC::default();
                    unsafe { src_tex.GetDesc(&mut desc) };
                    let actual_fp16 = desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
                    if (desc.Width != conv.src_w || desc.Height != conv.src_h)
                        && let Ok(rebuilt) = GpuYuvConverter::create(
                            &res.device,
                            &res.context,
                            desc.Width,
                            desc.Height,
                            conv.dst_w,
                            conv.dst_h,
                            conv.color_profile,
                            actual_fp16,
                        )
                    {
                        *conv = rebuilt;
                        rebuilt_conv = true;
                    }
                    let yuv_tex = conv.convert_with_dirty(src_tex, dirty_union)?.clone();
                    let is_p010 = conv.is_p010();
                    ((!dxgi_zero_copy).then_some((yuv_tex, is_p010)), false)
                } else {
                    (None, true)
                };
                if rebuilt_conv {
                    res.encoder.invalidate_dxgi_input_cache();
                }
                out
            };
            if let Some((yuv_tex, is_p010)) = readback_info {
                self.readback_yuv_texture(&yuv_tex, is_p010)?;
            } else if need_cpu_fallback {
                self.readback_bgra_cpu_nv12(src_tex)?;
            }
            self.has_valid_frame = true;
            Ok(())
        }

        fn build_encoded_frame(
            &mut self,
            payload: Bytes,
            out_pts_us: u64,
            submitted_at: Instant,
        ) -> EncodedVideoFrame {
            let mut header = make_video_header(
                &mut self.gop_id,
                &mut self.frame_id,
                out_pts_us,
                self.enc_width,
                self.enc_height,
                self.codec,
                &payload,
            );
            apply_video_color_flags(
                &mut header,
                self.color_profile.is_ten_bit(),
                self.color_profile.is_chroma_444(),
            );
            let encode_us = submitted_at.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            EncodedVideoFrame {
                header,
                payload,
                encode_us,
                acquired_at: Some(submitted_at),
            }
        }

        pub fn poll_queued_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
            let ready = {
                let res = self.res_mut()?;
                res.encoder.poll_ready_output()?
            };
            let Some(out) = ready else {
                return Ok(None);
            };
            if out.payload.is_empty() {
                return Ok(None);
            }
            Ok(Some(self.build_encoded_frame(
                out.payload,
                out.pts_us,
                out.submitted_at,
            )))
        }

        pub fn poll_encoded_frame_with_wait_info(
            &mut self,
            force_keyframe: bool,
        ) -> Result<(Option<EncodedVideoFrame>, bool)> {
            let has_valid_frame = self.has_valid_frame;
            let skip_acquire_wait =
                (force_keyframe && has_valid_frame) || self.res_mut()?.encoder.has_pending_output();
            let acquire_outcome = {
                let res = self.res_mut()?;
                res.source
                    .acquire_latest_texture(&res.device, &res.context, skip_acquire_wait)?
            };
            let work_start = Instant::now();

            let (got_new_frame, waited_in_kernel) = match acquire_outcome {
                AcquireTextureOutcome::Frame {
                    texture,
                    dirty_union,
                } => {
                    self.convert_src_texture(&texture, dirty_union)?;
                    (true, false)
                }
                AcquireTextureOutcome::TimedOutAfterWait => (false, true),
                AcquireTextureOutcome::NoFrame => (false, false),
            };

            if !got_new_frame && !(force_keyframe && self.has_valid_frame) {
                // Always drain any pipelined Async MFT outputs that completed after the last tick.
                // When `NoFrame` occurs while an Async MFT still has in-flight frames and an empty
                // output queue, wait up to `ASYNC_MFT_IDLE_DRAIN_WAIT_MS` (2ms) on its kernel event
                // waiter so NVENC wakes us in <0.1ms instead of falling into a blind 4ms sleep.
                let (ready, waited_in_mft) = {
                    let res = self.res_mut()?;
                    let should_wait_mft = !waited_in_kernel
                        && res.encoder.is_async_mft
                        && res.encoder.in_flight_count() > 0
                        && !res.encoder.has_queued_output();
                    if should_wait_mft {
                        let wait_started = Instant::now();
                        let out = res
                            .encoder
                            .poll_ready_output_wait(ASYNC_MFT_IDLE_DRAIN_WAIT_MS)?;
                        let waited =
                            out.is_none() && wait_started.elapsed() >= Duration::from_millis(1);
                        (out, waited)
                    } else {
                        (res.encoder.poll_ready_output()?, false)
                    }
                };
                if let Some(out) = ready
                    && !out.payload.is_empty()
                {
                    return Ok((
                        Some(self.build_encoded_frame(out.payload, out.pts_us, out.submitted_at)),
                        false,
                    ));
                }
                return Ok((None, waited_in_kernel || waited_in_mft));
            }

            let pts_us = self.started_at.elapsed().as_micros() as u64;
            let submit_started = Instant::now();
            let (encoded_payload, waited_in_mft) = {
                let cpu_yuv = &self.yuv_buf;
                let res = self
                    .resources
                    .as_mut()
                    .ok_or_else(|| anyhow!("WgcMfPipeline resources already released"))?;
                let sample = res.encoder.build_input_sample(pts_us, cpu_yuv)?;
                let out = res.encoder.encode_sample_with_pts(
                    &sample,
                    pts_us,
                    work_start,
                    force_keyframe,
                    80,
                )?;
                let waited = out.is_none()
                    && res.encoder.is_async_mft
                    && res.encoder.in_flight_count() > 0
                    && submit_started.elapsed() >= Duration::from_millis(1);
                (out, waited)
            };

            let Some(out) = encoded_payload else {
                return Ok((None, waited_in_mft));
            };
            if out.payload.is_empty() {
                return Ok((None, false));
            }

            Ok((
                Some(self.build_encoded_frame(out.payload, out.pts_us, out.submitted_at)),
                false,
            ))
        }

        /// Phase 1 (non-blocking): schedules GPU scale/convert + `CopyResource` into
        /// `still_staging_bgra` without blocking on a GPU fence. Call [`Self::poll_still_readback_into`]
        /// on subsequent idle ticks to map with `D3D11_MAP_FLAG_DO_NOT_WAIT`.
        pub fn begin_still_readback(&mut self) -> Result<bool> {
            let target_cap = u32::from(self.enc_width.max(self.enc_height))
                .min(still_worker::STILL_MAX_LONG_EDGE);
            let res = self.res_mut()?;
            res.pending_still = None;

            let src_tex: ID3D11Texture2D = match &res.source {
                CaptureSource::Wgc {
                    last_capture_frame, ..
                } => {
                    let Some(frame) = last_capture_frame.as_ref() else {
                        return Ok(false);
                    };
                    let surface = frame.Surface()?;
                    let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
                    unsafe { access.GetInterface() }?
                }
                CaptureSource::DxgiDupl { last_frame_tex, .. } => {
                    let Some(tex) = last_frame_tex.as_ref() else {
                        return Ok(false);
                    };
                    tex.clone()
                }
                CaptureSource::Gdi {
                    width,
                    height,
                    bgra_buf,
                    has_frame,
                    ..
                } => {
                    if !*has_frame || bgra_buf.is_empty() {
                        return Ok(false);
                    }
                    res.pending_still = Some(PendingStillStaging {
                        width: *width,
                        height: *height,
                        target_cap,
                        is_gdi: true,
                    });
                    return Ok(true);
                }
            };

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { src_tex.GetDesc(&mut desc) };
            let src_is_fp16 = desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
            let (cap_w, cap_h) =
                still_worker::cap_still_dimensions(desc.Width, desc.Height, target_cap);

            let need_gpu_convert = desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
                || cap_w < desc.Width
                || cap_h < desc.Height;
            let copy_source = if need_gpu_convert && cap_w > 0 && cap_h > 0 {
                let need_new_scaler = match res.still_scaler.as_ref() {
                    None => true,
                    Some(s) => {
                        s.src_w != desc.Width
                            || s.src_h != desc.Height
                            || s.dst_w != cap_w
                            || s.dst_h != cap_h
                            || s.src_is_fp16 != src_is_fp16
                    }
                };
                if need_new_scaler {
                    res.still_scaler = GpuBgraScaler::create(
                        &res.device,
                        &res.context,
                        desc.Width,
                        desc.Height,
                        cap_w,
                        cap_h,
                        src_is_fp16,
                    )
                    .ok();
                }
                match res
                    .still_scaler
                    .as_mut()
                    .and_then(|s| s.scale(&src_tex).ok())
                {
                    Some(scaled_tex) => scaled_tex,
                    None if desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM => src_tex,
                    None => return Ok(false),
                }
            } else {
                src_tex
            };

            let mut copy_desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { copy_source.GetDesc(&mut copy_desc) };

            let needs_recreate = match &res.still_staging_bgra {
                None => true,
                Some(tex) => {
                    let mut cur = D3D11_TEXTURE2D_DESC::default();
                    unsafe { tex.GetDesc(&mut cur) };
                    cur.Width != copy_desc.Width
                        || cur.Height != copy_desc.Height
                        || cur.Format != copy_desc.Format
                }
            };
            if needs_recreate {
                let mut sdesc = copy_desc;
                sdesc.Usage = D3D11_USAGE_STAGING;
                sdesc.BindFlags = 0;
                sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                sdesc.MiscFlags = 0;
                let mut tex: Option<ID3D11Texture2D> = None;
                unsafe { res.device.CreateTexture2D(&sdesc, None, Some(&mut tex)) }?;
                res.still_staging_bgra = tex;
            }
            let staging = res
                .still_staging_bgra
                .as_ref()
                .ok_or_else(|| anyhow!("still BGRA staging texture missing"))?
                .clone();

            unsafe {
                res.context.CopyResource(&staging, &copy_source);
                // Non-blocking submit so the GPU executes the staging copy during the 4ms idle
                // sleep even when no further desktop video frames are queued behind it.
                res.context.Flush();
            }
            res.pending_still = Some(PendingStillStaging {
                width: copy_desc.Width,
                height: copy_desc.Height,
                target_cap,
                is_gdi: false,
            });
            Ok(true)
        }

        /// Phase 2 (non-blocking): polls the pending staging texture using
        /// `D3D11_MAP_FLAG_DO_NOT_WAIT`. Returns `StillReadbackPoll::Pending` with 0.0ms stall
        /// on `DXGI_ERROR_WAS_STILL_DRAWING`.
        pub fn poll_still_readback_into(
            &mut self,
            out_buf: &mut Vec<u8>,
        ) -> Result<StillReadbackPoll> {
            let res = self.res_mut()?;
            let Some(pending) = res.pending_still else {
                return Ok(StillReadbackPoll::NotAvailable);
            };
            if pending.is_gdi {
                res.pending_still = None;
                if let CaptureSource::Gdi {
                    width,
                    height,
                    bgra_buf,
                    has_frame,
                    ..
                } = &res.source
                    && *has_frame
                    && !bgra_buf.is_empty()
                {
                    out_buf.clear();
                    out_buf.extend_from_slice(bgra_buf);
                    return Ok(StillReadbackPoll::Ready(
                        *width,
                        *height,
                        (*width as usize) * 4,
                        pending.target_cap,
                    ));
                }
                return Ok(StillReadbackPoll::NotAvailable);
            }

            let Some(staging) = res.still_staging_bgra.as_ref().cloned() else {
                res.pending_still = None;
                return Ok(StillReadbackPoll::NotAvailable);
            };

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            match unsafe {
                res.context.Map(
                    &staging,
                    0,
                    D3D11_MAP_READ,
                    D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                    Some(&mut mapped),
                )
            } {
                Ok(()) => {}
                Err(err) if err.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                    return Ok(StillReadbackPoll::Pending);
                }
                Err(err) => {
                    res.pending_still = None;
                    return Err(err.into());
                }
            }

            let row_pitch = mapped.RowPitch as usize;
            let dst_stride = (pending.width as usize) * 4;
            let height = pending.height as usize;
            let total_src = row_pitch.saturating_mul(height);
            out_buf.resize(dst_stride.saturating_mul(height), 0);
            let src_slice =
                unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), total_src) };
            for y in 0..height {
                let s0 = y * row_pitch;
                let d0 = y * dst_stride;
                out_buf[d0..d0 + dst_stride].copy_from_slice(&src_slice[s0..s0 + dst_stride]);
            }
            unsafe { res.context.Unmap(&staging, 0) };
            res.pending_still = None;

            Ok(StillReadbackPoll::Ready(
                pending.width,
                pending.height,
                dst_stride,
                pending.target_cap,
            ))
        }

        /// Cancels any pending Phase 1 staging readback immediately (e.g. when live motion resumes).
        pub fn cancel_still_readback(&mut self) {
            if let Ok(res) = self.res_mut() {
                res.pending_still = None;
            }
        }

        /// GPU-downscales (and converts FP16 HDR -> sRGB BGRA8 when active) and copies the last
        /// captured frame into `out_buf`, immediately unmapping D3D11 staging memory.
        pub fn capture_still_raw_into(
            &mut self,
            out_buf: &mut Vec<u8>,
        ) -> Result<Option<(u32, u32, usize, u32)>> {
            let target_cap = u32::from(self.enc_width.max(self.enc_height))
                .min(still_worker::STILL_MAX_LONG_EDGE);
            let res = self.res_mut()?;
            let src_tex: ID3D11Texture2D = match &res.source {
                CaptureSource::Wgc {
                    last_capture_frame, ..
                } => {
                    let Some(frame) = last_capture_frame.as_ref() else {
                        return Ok(None);
                    };
                    let surface = frame.Surface()?;
                    let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
                    unsafe { access.GetInterface() }?
                }
                CaptureSource::DxgiDupl { last_frame_tex, .. } => {
                    let Some(tex) = last_frame_tex.as_ref() else {
                        return Ok(None);
                    };
                    tex.clone()
                }
                CaptureSource::Gdi {
                    width,
                    height,
                    bgra_buf,
                    has_frame,
                    ..
                } => {
                    if !*has_frame || bgra_buf.is_empty() {
                        return Ok(None);
                    }
                    out_buf.clear();
                    out_buf.extend_from_slice(bgra_buf);
                    return Ok(Some((*width, *height, (*width as usize) * 4, target_cap)));
                }
            };

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { src_tex.GetDesc(&mut desc) };
            let src_is_fp16 = desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
            let (cap_w, cap_h) =
                still_worker::cap_still_dimensions(desc.Width, desc.Height, target_cap);

            // Convert FP16 HDR -> sRGB BGRA8 or downscale oversized captures on GPU before readback.
            let need_gpu_convert = desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
                || cap_w < desc.Width
                || cap_h < desc.Height;
            let copy_source = if need_gpu_convert && cap_w > 0 && cap_h > 0 {
                let need_new_scaler = match res.still_scaler.as_ref() {
                    None => true,
                    Some(s) => {
                        s.src_w != desc.Width
                            || s.src_h != desc.Height
                            || s.dst_w != cap_w
                            || s.dst_h != cap_h
                            || s.src_is_fp16 != src_is_fp16
                    }
                };
                if need_new_scaler {
                    res.still_scaler = GpuBgraScaler::create(
                        &res.device,
                        &res.context,
                        desc.Width,
                        desc.Height,
                        cap_w,
                        cap_h,
                        src_is_fp16,
                    )
                    .ok();
                }
                match res
                    .still_scaler
                    .as_mut()
                    .and_then(|s| s.scale(&src_tex).ok())
                {
                    Some(scaled_tex) => scaled_tex,
                    None if desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM => src_tex,
                    None => return Ok(None),
                }
            } else {
                src_tex
            };

            let mut copy_desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { copy_source.GetDesc(&mut copy_desc) };

            let needs_recreate = match &res.still_staging_bgra {
                None => true,
                Some(tex) => {
                    let mut cur = D3D11_TEXTURE2D_DESC::default();
                    unsafe { tex.GetDesc(&mut cur) };
                    cur.Width != copy_desc.Width
                        || cur.Height != copy_desc.Height
                        || cur.Format != copy_desc.Format
                }
            };
            if needs_recreate {
                let mut sdesc = copy_desc;
                sdesc.Usage = D3D11_USAGE_STAGING;
                sdesc.BindFlags = 0;
                sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                sdesc.MiscFlags = 0;
                let mut tex: Option<ID3D11Texture2D> = None;
                unsafe { res.device.CreateTexture2D(&sdesc, None, Some(&mut tex)) }?;
                res.still_staging_bgra = tex;
            }
            let staging = res
                .still_staging_bgra
                .as_ref()
                .ok_or_else(|| anyhow!("still BGRA staging texture missing"))?
                .clone();

            unsafe { res.context.CopyResource(&staging, &copy_source) };

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                res.context
                    .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            }?;
            let row_pitch = mapped.RowPitch as usize;
            let dst_stride = (copy_desc.Width as usize) * 4;
            let height = copy_desc.Height as usize;
            let total_src = row_pitch.saturating_mul(height);
            out_buf.resize(dst_stride.saturating_mul(height), 0);
            let src_slice =
                unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), total_src) };
            for y in 0..height {
                let s0 = y * row_pitch;
                let d0 = y * dst_stride;
                out_buf[d0..d0 + dst_stride].copy_from_slice(&src_slice[s0..s0 + dst_stride]);
            }
            unsafe { res.context.Unmap(&staging, 0) };

            Ok(Some((
                copy_desc.Width,
                copy_desc.Height,
                dst_stride,
                target_cap,
            )))
        }

        fn readback_yuv_texture(&mut self, yuv_tex: &ID3D11Texture2D, is_p010: bool) -> Result<()> {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { yuv_tex.GetDesc(&mut desc) };
            let (staging, context) = {
                let res = self.res_mut()?;
                let needs_recreate = match &res.staging_yuv {
                    None => true,
                    Some(tex) => {
                        let mut cur = D3D11_TEXTURE2D_DESC::default();
                        unsafe { tex.GetDesc(&mut cur) };
                        cur.Width != desc.Width
                            || cur.Height != desc.Height
                            || cur.Format != desc.Format
                    }
                };
                if needs_recreate {
                    let mut sdesc = desc;
                    sdesc.Usage = D3D11_USAGE_STAGING;
                    sdesc.BindFlags = 0;
                    sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                    sdesc.MiscFlags = 0;
                    let mut tex: Option<ID3D11Texture2D> = None;
                    unsafe { res.device.CreateTexture2D(&sdesc, None, Some(&mut tex)) }?;
                    res.staging_yuv = tex;
                }
                let staging = res
                    .staging_yuv
                    .as_ref()
                    .ok_or_else(|| anyhow!("YUV staging texture missing"))?
                    .clone();
                (staging, res.context.clone())
            };
            unsafe { context.CopyResource(&staging, yuv_tex) };

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }?;
            let w = self.enc_width as usize;
            let h = self.enc_height as usize;
            let row_bytes = if is_p010 { w * 2 } else { w };
            let pitch = mapped.RowPitch as usize;
            let uv_rows = h / 2;
            self.yuv_buf.resize(row_bytes * (h + uv_rows), 0);
            let src_total = pitch.saturating_mul(h + uv_rows);
            let src = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), src_total) };
            for row in 0..(h + uv_rows) {
                let s0 = row * pitch;
                let d0 = row * row_bytes;
                self.yuv_buf[d0..d0 + row_bytes].copy_from_slice(&src[s0..s0 + row_bytes]);
            }
            unsafe { context.Unmap(&staging, 0) };
            Ok(())
        }

        fn readback_bgra_cpu_nv12(&mut self, src_tex: &ID3D11Texture2D) -> Result<()> {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { src_tex.GetDesc(&mut desc) };
            let (staging, context) = {
                let res = self.res_mut()?;
                let needs_recreate = match &res.staging_bgra {
                    None => true,
                    Some(tex) => {
                        let mut cur = D3D11_TEXTURE2D_DESC::default();
                        unsafe { tex.GetDesc(&mut cur) };
                        cur.Width != desc.Width || cur.Height != desc.Height
                    }
                };
                if needs_recreate {
                    let mut sdesc = desc;
                    sdesc.Usage = D3D11_USAGE_STAGING;
                    sdesc.BindFlags = 0;
                    sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                    sdesc.MiscFlags = 0;
                    let mut tex: Option<ID3D11Texture2D> = None;
                    unsafe { res.device.CreateTexture2D(&sdesc, None, Some(&mut tex)) }?;
                    res.staging_bgra = tex;
                }
                let staging = res
                    .staging_bgra
                    .as_ref()
                    .ok_or_else(|| anyhow!("BGRA staging texture missing"))?
                    .clone();
                (staging, res.context.clone())
            };
            unsafe { context.CopyResource(&staging, src_tex) };

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }?;
            let row_pitch = mapped.RowPitch as usize;
            let total = row_pitch.saturating_mul(desc.Height as usize);
            let bgra_slice =
                unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), total) };
            bgra_to_nv12_bt709_studio(
                bgra_slice,
                (desc.Width as usize).min(self.enc_width as usize),
                (desc.Height as usize).min(self.enc_height as usize),
                row_pitch,
                &mut self.yuv_buf,
            );
            unsafe { context.Unmap(&staging, 0) };
            Ok(())
        }
    }

    impl Drop for WgcMfPipeline {
        fn drop(&mut self) {
            let _lifecycle_guard = PIPELINE_LIFECYCLE_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Ok(mut slot) = ACTIVE_GPU_SNAPSHOT.lock() {
                *slot = None;
            }
            if let Some(mut res) = self.resources.take() {
                res.encoder.shutdown();
                res.source.close_wgc();
                // Drop EVERY COM, WinRT/WGC, D3D11, DXGI, and Media Foundation interface
                // strictly BEFORE `CoUninitialize()`. Process-global Media Foundation remains
                // initialized (`ensure_mf_platform_started`) to prevent MF work-queue teardown races.
                drop(res);
            }
            unsafe {
                if self.com_initialized {
                    CoUninitialize();
                }
            }
        }
    }
}

/// Shared 16.16 fixed-point nearest-neighbor BGRA8 scaler (zero per-pixel `u64` division!)
/// used by both `capture::resize_bgra_nearest` and `still_worker::downscale_bgra_if_needed`.
pub fn scale_bgra_nearest_fixed16(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    src_stride: usize,
    dst_w: u32,
    dst_h: u32,
    force_opaque_alpha: bool,
) -> Result<Vec<u8>> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        anyhow::bail!(
            "scale_bgra_nearest_fixed16 requires non-zero source and destination dimensions"
        );
    }
    let src_row_bytes = (src_w as usize)
        .checked_mul(4)
        .ok_or_else(|| anyhow::anyhow!("source BGRA row byte overflow"))?;
    if src_stride < src_row_bytes {
        anyhow::bail!("source BGRA stride {src_stride} smaller than width*4 ({src_row_bytes})");
    }
    let required_src = (src_h as usize - 1)
        .checked_mul(src_stride)
        .and_then(|v| v.checked_add(src_row_bytes))
        .ok_or_else(|| anyhow::anyhow!("source BGRA dimensions overflow"))?;
    if bgra.len() < required_src {
        anyhow::bail!(
            "source BGRA buffer too small: got {} bytes, expected at least {}",
            bgra.len(),
            required_src
        );
    }
    let dst_stride = (dst_w as usize)
        .checked_mul(4)
        .ok_or_else(|| anyhow::anyhow!("destination BGRA row byte overflow"))?;
    let out_len = dst_stride
        .checked_mul(dst_h as usize)
        .ok_or_else(|| anyhow::anyhow!("destination BGRA dimensions overflow"))?;

    if src_w == dst_w && src_h == dst_h && src_stride == src_row_bytes && !force_opaque_alpha {
        return Ok(bgra[..out_len].to_vec());
    }

    let mut out = vec![0u8; out_len];
    if src_w == dst_w && src_h == dst_h {
        for y in 0..(dst_h as usize) {
            let src_row = &bgra[y * src_stride..y * src_stride + src_row_bytes];
            let dst_row = &mut out[y * dst_stride..(y + 1) * dst_stride];
            dst_row.copy_from_slice(src_row);
            if force_opaque_alpha {
                for px in dst_row.as_chunks_mut::<4>().0 {
                    px[3] = 255;
                }
            }
        }
        return Ok(out);
    }

    // 16.16 fixed-point steps computed ONCE outside the pixel loops (zero per-pixel division).
    let step_x: u64 = (u64::from(src_w) << 16) / u64::from(dst_w);
    let step_y: u64 = (u64::from(src_h) << 16) / u64::from(dst_h);
    let max_sx = (src_w - 1) as usize;
    let max_sy = (src_h - 1) as usize;

    let mut y_fp: u64 = 0;
    for dy in 0..(dst_h as usize) {
        let sy = ((y_fp >> 16) as usize).min(max_sy);
        y_fp = y_fp.wrapping_add(step_y);
        let src_row = &bgra[sy * src_stride..sy * src_stride + src_row_bytes];
        let dst_row = &mut out[dy * dst_stride..(dy + 1) * dst_stride];
        let mut x_fp: u64 = 0;
        for dx in 0..(dst_w as usize) {
            let sx = ((x_fp >> 16) as usize).min(max_sx);
            x_fp = x_fp.wrapping_add(step_x);
            let s = sx * 4;
            let d = dx * 4;
            dst_row[d] = src_row[s];
            dst_row[d + 1] = src_row[s + 1];
            dst_row[d + 2] = src_row[s + 2];
            dst_row[d + 3] = if force_opaque_alpha {
                255
            } else {
                src_row[s + 3]
            };
        }
    }
    Ok(out)
}

/// Nearest-neighbor BGRA scaler for snapshot/live thumbnail frames (backed by shared 16.16
/// fixed-point helper [`scale_bgra_nearest_fixed16`]).
pub fn resize_bgra_nearest(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Result<Vec<u8>> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        anyhow::bail!("resize_bgra_nearest requires non-zero source and destination dimensions");
    }
    scale_bgra_nearest_fixed16(bgra, src_w, src_h, (src_w as usize) * 4, dst_w, dst_h, true)
}

/// Testable display JPEG capture pipeline preferring an already GPU-scaled BGRA frame (e.g. from
/// an active D3D11 `GpuBgraScaler`) before falling back to CPU GDI capture + 16.16 fixed-point resize.
pub fn capture_display_jpeg_with_gpu_preferred<G, C, E>(
    monitor_bounds: (i32, i32, i32, i32),
    max_width: u16,
    quality: f32,
    gpu_scaled_fn: G,
    gdi_capture_fn: C,
    mut encode_fn: E,
) -> Result<(u16, u16, Vec<u8>)>
where
    G: FnOnce((i32, i32, i32, i32), u16) -> Option<(u32, u32, Vec<u8>)>,
    C: FnOnce((i32, i32, i32, i32)) -> Result<(u32, u32, Vec<u8>)>,
    E: FnMut(&[u8], u32, u32, usize, f32) -> Result<Vec<u8>>,
{
    let effective_max_w = if max_width == 0 {
        1280
    } else {
        max_width.clamp(64, 3840)
    };
    let clamped_quality = crate::png_util::clamp_jpeg_quality(quality);
    if let Some((gw, gh, gbgra)) = gpu_scaled_fn(monitor_bounds, effective_max_w) {
        let (dst_w, dst_h) = compute_snapshot_dimensions(gw, gh, effective_max_w);
        let encoded = if u32::from(dst_w) != gw || u32::from(dst_h) != gh {
            let scaled = resize_bgra_nearest(&gbgra, gw, gh, u32::from(dst_w), u32::from(dst_h))?;
            encode_fn(
                &scaled,
                u32::from(dst_w),
                u32::from(dst_h),
                usize::from(dst_w) * 4,
                clamped_quality,
            )?
        } else {
            encode_fn(&gbgra, gw, gh, (gw as usize) * 4, clamped_quality)?
        };
        if !encoded.is_empty() {
            return Ok((dst_w, dst_h, encoded));
        }
    }
    capture_display_jpeg_with(
        monitor_bounds,
        effective_max_w,
        clamped_quality,
        gdi_capture_fn,
        encode_fn,
    )
}

/// Testable display JPEG capture pipeline accepting pluggable BGRA capture and JPEG encoder closures.
pub fn capture_display_jpeg_with<C, E>(
    monitor_bounds: (i32, i32, i32, i32),
    max_width: u16,
    quality: f32,
    capture_fn: C,
    encode_fn: E,
) -> Result<(u16, u16, Vec<u8>)>
where
    C: FnOnce((i32, i32, i32, i32)) -> Result<(u32, u32, Vec<u8>)>,
    E: FnOnce(&[u8], u32, u32, usize, f32) -> Result<Vec<u8>>,
{
    let effective_max_w = if max_width == 0 {
        1280
    } else {
        max_width.clamp(64, 3840)
    };
    let clamped_quality = crate::png_util::clamp_jpeg_quality(quality);
    let (src_w, src_h, bgra) = capture_fn(monitor_bounds)?;
    let (dst_w, dst_h) = compute_snapshot_dimensions(src_w, src_h, effective_max_w);
    let encoded = if dst_w as u32 != src_w || dst_h as u32 != src_h {
        let scaled = resize_bgra_nearest(&bgra, src_w, src_h, dst_w as u32, dst_h as u32)?;
        encode_fn(
            &scaled,
            dst_w as u32,
            dst_h as u32,
            (dst_w as usize) * 4,
            clamped_quality,
        )?
    } else {
        encode_fn(&bgra, src_w, src_h, (src_w as usize) * 4, clamped_quality)?
    };
    if encoded.is_empty() {
        anyhow::bail!("display JPEG encoder returned empty bytes");
    }
    Ok((dst_w, dst_h, encoded))
}

/// Captures a bounded JPEG screenshot of `monitor_bounds` directly in memory, preferring GPU
/// `GpuBgraScaler` downscale before PCIe readback whenever a live D3D11 capture pipeline owns
/// `monitor_bounds` and falling back cleanly to GDI when idle.
pub fn capture_display_jpeg_in_memory(
    monitor_bounds: (i32, i32, i32, i32),
    max_width: u16,
    quality: f32,
) -> Result<(u16, u16, Vec<u8>)> {
    #[cfg(windows)]
    {
        capture_display_jpeg_with_gpu_preferred(
            monitor_bounds,
            max_width,
            quality,
            windows_pipeline::try_capture_display_gpu_scaled_bgra_win32,
            |bounds| capture_region_or_window_bgra_win32(bounds, None, max_width),
            crate::png_util::encode_bgra_to_jpeg,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (monitor_bounds, max_width, quality);
        anyhow::bail!("display JPEG capture is only available on Windows")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_gdi_readback_dimensions_downscales_monitor_and_preserves_window() {
        // 4K full-monitor capture with max_width=1280 -> StretchBlt directly to 1280x720.
        assert_eq!(
            compute_gdi_readback_dimensions(3840, 2160, None, 1280),
            (1280, 720, true)
        );
        assert_eq!(
            compute_gdi_readback_dimensions(3840, 2160, Some(0), 1280),
            (1280, 720, true)
        );
        // Window capture keeps native size so PrintWindow renders cleanly.
        assert_eq!(
            compute_gdi_readback_dimensions(2560, 1440, Some(42), 1280),
            (2560, 1440, false)
        );
        // Monitor already within max_width uses 1:1 BitBlt without upscaling.
        assert_eq!(
            compute_gdi_readback_dimensions(1280, 720, None, 1280),
            (1280, 720, false)
        );
        assert_eq!(
            compute_gdi_readback_dimensions(800, 600, None, 1280),
            (800, 600, false)
        );
    }

    #[test]
    fn capture_display_jpeg_with_scales_and_clamps_quality() {
        let mut seen_stride = 0usize;
        let mut seen_quality = 0.0f32;
        let (w, h, bytes) = capture_display_jpeg_with(
            (0, 0, 1920, 1080),
            0,
            2.5,
            |_bounds| Ok((1920, 1080, vec![0xAA; 1920 * 1080 * 4])),
            |buf, w, h, stride, q| {
                seen_stride = stride;
                seen_quality = q;
                assert_eq!(buf.len(), (w as usize) * (h as usize) * 4);
                Ok(vec![0xFF, 0xD8, 0xFF, 0xD9])
            },
        )
        .expect("capture helper");
        assert_eq!((w, h), (1280, 720));
        assert_eq!(seen_stride, 1280 * 4);
        assert!((0.9..=1.0).contains(&seen_quality));
        assert_eq!(bytes, vec![0xFF, 0xD8, 0xFF, 0xD9]);
    }

    #[test]
    fn compute_encode_dimensions_preserves_aspect_and_caps_4k_cleanly() {
        assert_eq!(
            compute_encode_dimensions(3840, 2160, 2560, 1600),
            (2560, 1440)
        );
        assert_eq!(
            compute_encode_dimensions(1920, 1080, 2560, 1600),
            (1920, 1080)
        );
        assert_eq!(
            compute_encode_dimensions(3840, 2160, 3840, 2160),
            (3840, 2160)
        );
        assert_eq!(compute_encode_dimensions(3840, 2160, 0, 0), (2560, 1440));
    }

    #[test]
    fn capture_control_clamps_tracks_keyframe_generation_and_warm_pause_state() {
        let ctrl = CaptureControl::new(120, 45_000, true);
        assert_eq!(ctrl.target_fps(), 120);
        assert_eq!(ctrl.target_bitrate_kbps(), 45_000);
        assert!(ctrl.hide_cursor());
        assert!(!ctrl.is_paused());
        assert!(!ctrl.is_stopped());

        ctrl.set_paused(true);
        assert!(ctrl.is_paused());
        assert!(!ctrl.is_stopped());

        let g0 = ctrl.keyframe_generation();
        ctrl.request_keyframe();
        ctrl.set_paused(false);
        assert!(!ctrl.is_paused());
        assert_eq!(ctrl.keyframe_generation(), g0 + 1);
        ctrl.set_target_fps(240);
        assert_eq!(ctrl.target_fps(), 120);
    }

    #[test]
    fn video_color_mode_parses_wire_strings_and_gates_p010_hevc() {
        assert_eq!(VideoColorMode::from_wire("auto"), VideoColorMode::Auto);
        assert_eq!(VideoColorMode::from_wire(""), VideoColorMode::Auto);
        assert_eq!(
            VideoColorMode::from_wire("10bit_420"),
            VideoColorMode::Hdr10Bit420
        );
        assert_eq!(
            VideoColorMode::from_wire(" 10BIT "),
            VideoColorMode::Hdr10Bit420
        );
        assert_eq!(VideoColorMode::from_wire("444"), VideoColorMode::Chroma444);
        assert_eq!(
            VideoColorMode::from_wire("8bit_420"),
            VideoColorMode::Sdr8Bit420
        );
        assert_eq!(VideoColorMode::Hdr10Bit420.as_wire(), "10bit_420");
        assert_eq!(VideoColorMode::Auto.as_wire(), "auto");

        assert!(wants_p010_hevc(
            VideoCodec::Hevc,
            VideoColorMode::Hdr10Bit420
        ));
        assert!(!wants_p010_hevc(
            VideoCodec::H264,
            VideoColorMode::Hdr10Bit420
        ));
        assert!(!wants_p010_hevc(VideoCodec::Hevc, VideoColorMode::Auto));
        assert!(!wants_p010_hevc(
            VideoCodec::Hevc,
            VideoColorMode::Sdr8Bit420
        ));
    }

    #[test]
    fn capture_extras_defaults_and_non_windows_gdi_returns_clean_error() {
        let extras = CaptureExtras::default();
        assert_eq!(extras.color_mode, VideoColorMode::Auto);
        assert_eq!(extras.target_device_name, None);

        #[cfg(not(windows))]
        {
            assert!(capture_gdi_desktop_bgra().is_err());
            assert!(capture_gdi_still_frame(1, 1).is_err());
        }
    }

    #[test]
    fn capture_retry_logging_and_consecutive_error_thresholds_work_as_designed() {
        assert!(!should_log_capture_retry(0));
        assert!(should_log_capture_retry(1));
        for attempt in 2..=9 {
            assert!(!should_log_capture_retry(attempt));
        }
        assert!(should_log_capture_retry(10));
        assert!(should_log_capture_retry(20));

        assert_eq!(CAPTURE_CONSECUTIVE_ERROR_THRESHOLD, 3);
        assert!(!should_restart_pipeline_after_error(2));
        assert!(should_restart_pipeline_after_error(3));

        for attempt in 1..=6 {
            assert_eq!(
                capture_start_retry_delay(attempt),
                std::time::Duration::from_millis(80)
            );
        }
        assert_eq!(
            capture_start_retry_delay(7),
            std::time::Duration::from_millis(500)
        );

        let started = std::time::Instant::now();
        sleep_interruptible(CAPTURE_START_RETRY_DELAY, CAPTURE_RETRY_SLICE, || true);
        assert!(started.elapsed() < std::time::Duration::from_millis(50));
    }

    #[cfg(not(windows))]
    #[test]
    fn spawn_capture_loop_keeps_retrying_until_stopped_cleanly() {
        let control = CaptureControl::new(60, 20_000, false);
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let handle = spawn_capture_loop_with_still(
            CaptureConfig::default(),
            CaptureExtras::default(),
            Arc::clone(&control),
            tx,
            None,
        );
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert!(!handle.is_finished());

        let stop_at = std::time::Instant::now();
        control.stop();
        handle.join().expect("capture thread should exit cleanly");
        assert!(stop_at.elapsed() < std::time::Duration::from_millis(250));
    }

    #[cfg(not(windows))]
    #[test]
    fn spawn_capture_loop_warm_pause_sleeps_in_10ms_slices_and_stops_promptly() {
        let control = CaptureControl::new(60, 20_000, false);
        control.set_paused(true);
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let handle = spawn_capture_loop_with_still(
            CaptureConfig::default(),
            CaptureExtras::default(),
            Arc::clone(&control),
            tx,
            None,
        );
        std::thread::sleep(std::time::Duration::from_millis(35));
        assert!(control.is_paused());
        assert!(!handle.is_finished());

        let stop_at = std::time::Instant::now();
        control.stop();
        handle
            .join()
            .expect("paused capture thread should exit cleanly");
        assert!(stop_at.elapsed() < std::time::Duration::from_millis(80));
    }

    #[test]
    fn dxgi_pointer_only_frames_skipped_when_hide_cursor_enabled_and_pacer_bounds_120hz() {
        assert_eq!(YUV_RING_SLOTS, 3);
        assert!(dxgi_should_process_frame(0, 0, false, true));
        assert!(!dxgi_should_process_frame(0, 0, true, true));
        assert!(dxgi_should_process_frame(1, 0, true, true));
        assert!(dxgi_should_process_frame(0, 12345, true, true));

        let now = std::time::Instant::now();
        let budget = std::time::Duration::from_micros(8_333);
        let mut deadline = now + budget;
        let wait = compute_next_frame_wait(now, &mut deadline, budget).unwrap();
        assert_eq!(wait, std::time::Duration::from_millis(8));
        assert_eq!(
            compute_next_frame_wait(now + budget, &mut deadline, budget),
            None
        );

        let pacer = HighResPacer::new();
        pacer.wait(std::time::Duration::from_millis(1));
    }

    #[tokio::test]
    async fn capture_error_recovery_keeps_gop_frame_and_still_ids_strictly_monotonic_over_quic() {
        use std::sync::atomic::AtomicUsize;
        use std::time::Duration;
        use vela_transport::{ReceivedMedia, VelaServer, connect_race};

        struct FakeRecoveryPipeline {
            generation: usize,
            step: usize,
            gop_id: u32,
            frame_id: u32,
        }

        impl CapturePipelineOps for FakeRecoveryPipeline {
            fn active_dimensions(&self) -> (u16, u16) {
                (1920, 1080)
            }
            fn active_codec(&self) -> VideoCodec {
                VideoCodec::H264
            }
            fn active_color_profile(&self) -> CaptureColorProfile {
                CaptureColorProfile::Sdr8Bit420Bt709
            }
            fn is_ten_bit(&self) -> bool {
                false
            }
            fn is_hardware_encoder(&self) -> bool {
                false
            }
            fn is_gpu_zero_copy(&self) -> bool {
                false
            }
            fn set_hide_cursor(&mut self, _hide: bool) {}
            fn set_bitrate_kbps(&mut self, _kbps: u32) {}
            fn poll_queued_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
                Ok(None)
            }
            fn poll_encoded_frame(
                &mut self,
                force_keyframe: bool,
            ) -> Result<Option<EncodedVideoFrame>> {
                self.step += 1;
                if self.generation == 1 {
                    // Emit GOP 1 frames 1..=5, then GOP 2 frames 6..=10, then 3 consecutive errors.
                    if self.step <= 10 {
                        let is_idr = self.step == 1 || self.step == 6;
                        let payload = if is_idr {
                            Bytes::from_static(b"\x00\x00\x00\x01\x65idr")
                        } else {
                            Bytes::from_static(b"\x00\x00\x00\x01\x41pframe")
                        };
                        let header = make_video_header(
                            &mut self.gop_id,
                            &mut self.frame_id,
                            (self.step as u64) * 10_000,
                            1920,
                            1080,
                            VideoCodec::H264,
                            &payload,
                        );
                        return Ok(Some(EncodedVideoFrame {
                            header,
                            payload,
                            encode_us: 100,
                            acquired_at: None,
                        }));
                    }
                    anyhow::bail!(
                        "simulated DXGI_ERROR_ACCESS_LOST poll failure {}",
                        self.step
                    );
                }

                // Recovered pipeline #2 starts fresh at gop_id=0, frame_id=0 (exact WgcMfPipeline behavior).
                if self.step == 1 {
                    assert!(
                        force_keyframe,
                        "recovered pipeline must request an immediate IDR keyframe"
                    );
                    let payload = Bytes::from_static(b"\x00\x00\x00\x01\x65recovered-idr");
                    let header = make_video_header(
                        &mut self.gop_id,
                        &mut self.frame_id,
                        200_000,
                        1920,
                        1080,
                        VideoCodec::H264,
                        &payload,
                    );
                    assert_eq!((header.gop_id, header.frame_id), (1, 1));
                    return Ok(Some(EncodedVideoFrame {
                        header,
                        payload,
                        encode_us: 120,
                        acquired_at: None,
                    }));
                }
                if self.step == 2 {
                    let payload = Bytes::from_static(b"\x00\x00\x00\x01\x41recovered-p");
                    let header = make_video_header(
                        &mut self.gop_id,
                        &mut self.frame_id,
                        216_000,
                        1920,
                        1080,
                        VideoCodec::H264,
                        &payload,
                    );
                    assert_eq!((header.gop_id, header.frame_id), (1, 2));
                    return Ok(Some(EncodedVideoFrame {
                        header,
                        payload,
                        encode_us: 90,
                        acquired_at: None,
                    }));
                }
                // Idle so StillFrameDebouncer triggers on the recovered anchor.
                Ok(None)
            }
            fn capture_still_raw_into(
                &mut self,
                out_buf: &mut Vec<u8>,
            ) -> Result<Option<(u32, u32, usize, u32)>> {
                out_buf.clear();
                out_buf.resize(4 * 4 * 4, 255);
                Ok(Some((4, 4, 16, 2560)))
            }
        }

        let control = CaptureControl::new(120, 20_000, false);
        control.set_still_overlay_enabled(true);
        let (video_tx, mut video_rx) = tokio::sync::mpsc::channel(32);
        let (still_tx, mut still_rx) = tokio::sync::mpsc::channel(4);
        let starts = Arc::new(AtomicUsize::new(0));
        let starts_bg = Arc::clone(&starts);
        let ctrl_bg = Arc::clone(&control);

        let handle = std::thread::spawn(move || {
            run_capture_loop_with_factory(
                CaptureConfig {
                    width: 1920,
                    height: 1080,
                    fps: 120,
                    bitrate_kbps: 20_000,
                    codec: VideoCodec::H264,
                    prefer_virtual_display: true,
                    hide_cursor: false,
                },
                CaptureExtras::default(),
                ctrl_bg,
                video_tx,
                Some(still_tx),
                Duration::from_millis(20),
                Duration::from_millis(10),
                move |_cfg, _extras| {
                    let generation = starts_bg.fetch_add(1, Ordering::SeqCst) + 1;
                    Ok(FakeRecoveryPipeline {
                        generation,
                        step: 0,
                        gop_id: 0,
                        frame_id: 0,
                    })
                },
            );
        });

        let mut frames = Vec::new();
        for _ in 0..12 {
            let f = tokio::time::timeout(Duration::from_secs(3), video_rx.recv())
                .await
                .expect("video frame timeout")
                .expect("video channel open");
            frames.push(f);
        }
        let still = tokio::time::timeout(Duration::from_secs(3), still_rx.recv())
            .await
            .expect("still frame timeout")
            .expect("still channel open");

        control.stop();
        handle.join().expect("capture loop exits cleanly");

        assert_eq!(starts.load(Ordering::SeqCst), 2);
        assert_eq!(
            (frames[9].header.gop_id, frames[9].header.frame_id),
            (2, 10)
        );
        // Recovered IDR MUST advance strictly above emitted (gop=2, frame=10)!
        assert!(frames[10].header.is_keyframe());
        assert_eq!(frames[10].header.gop_id, 3);
        assert_eq!(frames[10].header.frame_id, 11);
        assert_eq!(
            (frames[11].header.gop_id, frames[11].header.frame_id),
            (3, 12)
        );
        // StillFrame emitted after recovery MUST carry the exact monotonic offset anchor (3, 12)!
        assert_eq!(
            (still.header.gop_id, still.header.frame_id),
            (3, 12),
            "StillFrame must use the exact monotonic recovery anchor instead of reset (1, 2)"
        );

        // Verify ALL pre-recovery + recovered frames + recovered StillFrame pass through real
        // VelaSession::send_video_frame (SendVideoState::prepare_frame) and arrive at the viewer
        // (VideoReorderBuffer::should_accept_header).
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let srv_ref = Arc::clone(&server);
        let srv_task = tokio::spawn(async move { srv_ref.accept().await.expect("accept") });
        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect");
        // In QUIC, client bidi control stream-0 opens on the wire upon first write, completing
        // server `accept_bi()`.
        client
            .send_control(&vela_protocol::ControlMessage::Ping { ts_us: 1 })
            .await
            .expect("open control stream");
        let server_session = srv_task.await.unwrap();

        for f in &frames {
            server_session
                .send_video_frame(f.header, f.payload.clone())
                .await
                .expect("send_video_frame");
        }
        server_session
            .send_still_frame(still.header, still.payload.clone())
            .await
            .expect("send_still_frame");

        let mut saw_recovered_idr = false;
        let mut saw_recovered_p = false;
        let mut saw_recovered_still = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while !(saw_recovered_idr && saw_recovered_p && saw_recovered_still)
            && tokio::time::Instant::now() < deadline
        {
            match tokio::time::timeout(Duration::from_millis(500), client.recv_media()).await {
                Ok(Ok(ReceivedMedia::Video { header, .. })) => {
                    if header.gop_id == 3 && header.frame_id == 11 && header.is_keyframe() {
                        saw_recovered_idr = true;
                    }
                    if header.gop_id == 3 && header.frame_id == 12 && !header.is_keyframe() {
                        saw_recovered_p = true;
                    }
                }
                Ok(Ok(ReceivedMedia::Still { header, .. })) => {
                    if header.gop_id == 3 && header.frame_id == 12 {
                        saw_recovered_still = true;
                    }
                }
                _ => break,
            }
        }
        assert!(
            saw_recovered_idr,
            "recovered GOP 3 IDR must pass SendVideoState & viewer reorder"
        );
        assert!(
            saw_recovered_p,
            "recovered GOP 3 P-frame must pass SendVideoState & viewer reorder"
        );
        assert!(
            saw_recovered_still,
            "recovered StillFrame (3, 12) must deliver cleanly"
        );
        client.close();
        server_session.close();
        server.close();
    }

    #[test]
    fn capture_enqueue_handles_backpressure_without_blocking_and_flags_idr_on_ref_drop() {
        use vela_protocol::{VIDEO_FLAG_DISPOSABLE, VIDEO_FLAG_KEYFRAME};

        let make_frame = |frame_id: u32, flags: u8| EncodedVideoFrame {
            header: VideoFrameHeader {
                gop_id: 1,
                frame_id,
                pts_us: frame_id as u64 * 8_333,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags,
            },
            payload: Bytes::from_static(b"nal"),
            encode_us: 100,
            acquired_at: None,
        };

        let control = CaptureControl::new(120, 20_000, false);
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);

        // 1. Capacity available -> Sent
        assert_eq!(
            try_enqueue_capture_frame(
                &tx,
                &control,
                make_frame(1, VIDEO_FLAG_KEYFRAME),
                std::time::Duration::from_millis(10)
            ),
            CaptureEnqueueOutcome::Sent
        );

        // 2. Queue full + disposable frame -> immediately DroppedDisposable (0ms wait)
        let t0 = std::time::Instant::now();
        assert_eq!(
            try_enqueue_capture_frame(
                &tx,
                &control,
                make_frame(2, VIDEO_FLAG_DISPOSABLE),
                std::time::Duration::from_millis(50)
            ),
            CaptureEnqueueOutcome::DroppedDisposable
        );
        assert!(t0.elapsed() < std::time::Duration::from_millis(20));

        // 3. Queue full + reference P-frame -> bounded wait then DroppedReferenceNeedsIdr
        assert_eq!(
            try_enqueue_capture_frame(
                &tx,
                &control,
                make_frame(3, 0),
                std::time::Duration::from_millis(6)
            ),
            CaptureEnqueueOutcome::DroppedReferenceNeedsIdr
        );

        // 4. Queue full + pause requested -> yields immediately with InterruptedByControl
        control.set_paused(true);
        let t_pause = std::time::Instant::now();
        assert_eq!(
            try_enqueue_capture_frame(
                &tx,
                &control,
                make_frame(4, 0),
                std::time::Duration::from_millis(200)
            ),
            CaptureEnqueueOutcome::InterruptedByControl
        );
        assert!(t_pause.elapsed() < std::time::Duration::from_millis(25));

        // 5. Receiver dropped -> ChannelClosed
        drop(rx.try_recv());
        drop(rx);
        assert_eq!(
            try_enqueue_capture_frame(
                &tx,
                &control,
                make_frame(5, 0),
                std::time::Duration::from_millis(10)
            ),
            CaptureEnqueueOutcome::ChannelClosed
        );
    }

    #[test]
    fn fallback_mft_encode_dimensions_rescues_tall_portrait_within_2160_limit() {
        // Tab S9 Ultra portrait (1848x2960) exceeds 2160/2304 MFT height limits on some GPUs/SW MFT.
        let (fb_w, fb_h) = fallback_mft_encode_dimensions(1848, 2960).unwrap();
        assert_eq!(fb_h, 2160);
        assert_eq!(fb_w % 2, 0);
        assert!((1346..=1350).contains(&fb_w), "fb_w={fb_w}");

        // Standard 2560x1600 / 1920x1080 needs no fallback.
        assert_eq!(fallback_mft_encode_dimensions(2560, 1600), None);
        assert_eq!(fallback_mft_encode_dimensions(1920, 1080), None);
    }

    #[tokio::test]
    async fn wgc_content_size_change_recovers_even_when_interleaved_with_idle_none_polls() {
        use std::sync::atomic::AtomicUsize;
        use std::time::Duration;

        struct RotatingIdlePipeline {
            generation: usize,
            step: usize,
            gop_id: u32,
            frame_id: u32,
        }

        impl CapturePipelineOps for RotatingIdlePipeline {
            fn active_dimensions(&self) -> (u16, u16) {
                if self.generation == 1 {
                    (2960, 1848)
                } else {
                    (1848, 2960)
                }
            }
            fn active_codec(&self) -> VideoCodec {
                VideoCodec::H264
            }
            fn active_color_profile(&self) -> CaptureColorProfile {
                CaptureColorProfile::Sdr8Bit420Bt709
            }
            fn is_ten_bit(&self) -> bool {
                false
            }
            fn is_hardware_encoder(&self) -> bool {
                false
            }
            fn is_gpu_zero_copy(&self) -> bool {
                false
            }
            fn set_hide_cursor(&mut self, _hide: bool) {}
            fn set_bitrate_kbps(&mut self, _kbps: u32) {}
            fn poll_queued_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
                Ok(None)
            }
            fn poll_encoded_frame(
                &mut self,
                _force_keyframe: bool,
            ) -> Result<Option<EncodedVideoFrame>> {
                self.step += 1;
                if self.generation == 1 {
                    if self.step == 1 {
                        let payload = Bytes::from_static(b"\x00\x00\x00\x01\x65land-idr");
                        let header = make_video_header(
                            &mut self.gop_id,
                            &mut self.frame_id,
                            10_000,
                            2960,
                            1848,
                            VideoCodec::H264,
                            &payload,
                        );
                        return Ok(Some(EncodedVideoFrame {
                            header,
                            payload,
                            encode_us: 100,
                            acquired_at: None,
                        }));
                    }
                    // Single ContentSize change error (historically wiped by subsequent Ok(None) polls!).
                    anyhow::bail!(
                        "WGC capture ContentSize changed from 2960x1848 to 1848x2960; reopening capture pipeline"
                    );
                }
                if self.step == 1 {
                    let payload = Bytes::from_static(b"\x00\x00\x00\x01\x65port-idr");
                    let header = make_video_header(
                        &mut self.gop_id,
                        &mut self.frame_id,
                        50_000,
                        1848,
                        2960,
                        VideoCodec::H264,
                        &payload,
                    );
                    return Ok(Some(EncodedVideoFrame {
                        header,
                        payload,
                        encode_us: 100,
                        acquired_at: None,
                    }));
                }
                Ok(None)
            }
            fn capture_still_raw_into(
                &mut self,
                _out_buf: &mut Vec<u8>,
            ) -> Result<Option<(u32, u32, usize, u32)>> {
                Ok(None)
            }
        }

        let control = CaptureControl::new(60, 20_000, false);
        let (video_tx, mut video_rx) = tokio::sync::mpsc::channel(8);
        let starts = Arc::new(AtomicUsize::new(0));
        let starts_bg = Arc::clone(&starts);
        let ctrl_bg = Arc::clone(&control);
        let handle = std::thread::spawn(move || {
            run_capture_loop_with_factory(
                CaptureConfig::default(),
                CaptureExtras::default(),
                ctrl_bg,
                video_tx,
                None,
                Duration::from_millis(250),
                Duration::from_millis(10),
                move |_cfg, _extras| {
                    let generation = starts_bg.fetch_add(1, Ordering::SeqCst) + 1;
                    Ok(RotatingIdlePipeline {
                        generation,
                        step: 0,
                        gop_id: 0,
                        frame_id: 0,
                    })
                },
            );
        });

        let f1 = tokio::time::timeout(Duration::from_secs(2), video_rx.recv())
            .await
            .expect("initial landscape frame")
            .expect("open");
        assert_eq!((f1.header.width, f1.header.height), (2960, 1848));

        let f2 = tokio::time::timeout(Duration::from_secs(2), video_rx.recv())
            .await
            .expect("recovered portrait frame must arrive immediately after WGC ContentSize change")
            .expect("open");
        assert_eq!((f2.header.width, f2.header.height), (1848, 2960));
        assert!(f2.header.is_keyframe());
        assert!(f2.header.gop_id > f1.header.gop_id);

        control.stop();
        handle.join().expect("clean stop");
        assert_eq!(starts.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn dxgi_acquire_wait_ms_selects_initial_steady_and_nonblocking_timeouts() {
        assert_eq!(
            dxgi_acquire_wait_ms(false, false),
            DXGI_ACQUIRE_INITIAL_WAIT_MS
        );
        assert_eq!(dxgi_acquire_wait_ms(false, false), 16);
        assert_eq!(
            dxgi_acquire_wait_ms(true, false),
            DXGI_ACQUIRE_STEADY_WAIT_MS
        );
        assert_eq!(dxgi_acquire_wait_ms(true, false), 8);
        assert_eq!(dxgi_acquire_wait_ms(false, true), 0);
        assert_eq!(dxgi_acquire_wait_ms(true, true), 0);
    }

    #[test]
    fn dxgi_kernel_timeout_skips_redundant_pacer_sleep_and_144hz_stays_paced_to_60fps() {
        use std::sync::atomic::AtomicUsize;
        use std::time::{Duration, Instant};

        // 1. Kernel-blocking DXGI timeout (`waited_in_kernel == true`) must NOT incur an extra
        //    blind 8ms pacer sleep after `Ok((None, true))`.
        struct KernelWaitTimeoutPipeline {
            polls: Arc<AtomicUsize>,
        }
        impl CapturePipelineOps for KernelWaitTimeoutPipeline {
            fn active_dimensions(&self) -> (u16, u16) {
                (1920, 1080)
            }
            fn active_codec(&self) -> VideoCodec {
                VideoCodec::H264
            }
            fn active_color_profile(&self) -> CaptureColorProfile {
                CaptureColorProfile::Sdr8Bit420Bt709
            }
            fn is_ten_bit(&self) -> bool {
                false
            }
            fn is_hardware_encoder(&self) -> bool {
                true
            }
            fn is_gpu_zero_copy(&self) -> bool {
                true
            }
            fn set_hide_cursor(&mut self, _hide: bool) {}
            fn set_bitrate_kbps(&mut self, _kbps: u32) {}
            fn poll_queued_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
                Ok(None)
            }
            fn poll_encoded_frame(
                &mut self,
                _force_keyframe: bool,
            ) -> Result<Option<EncodedVideoFrame>> {
                Ok(None)
            }
            fn poll_encoded_frame_with_wait_info(
                &mut self,
                _force_keyframe: bool,
            ) -> Result<(Option<EncodedVideoFrame>, bool)> {
                let n = self.polls.fetch_add(1, Ordering::SeqCst) + 1;
                // Simulate 8ms kernel wait returning DXGI_ERROR_WAIT_TIMEOUT on the first 4 calls,
                // then immediately waking up when stopped.
                if n <= 4 {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Ok((None, true))
            }
            fn capture_still_raw_into(
                &mut self,
                _out_buf: &mut Vec<u8>,
            ) -> Result<Option<(u32, u32, usize, u32)>> {
                Ok(None)
            }
        }

        let control = CaptureControl::new(60, 20_000, false);
        let (video_tx, _video_rx) = tokio::sync::mpsc::channel(8);
        let polls = Arc::new(AtomicUsize::new(0));
        let polls_bg = Arc::clone(&polls);
        let ctrl_bg = Arc::clone(&control);
        let t0 = Instant::now();
        let handle = std::thread::spawn(move || {
            run_capture_loop_with_factory(
                CaptureConfig::default(),
                CaptureExtras::default(),
                ctrl_bg,
                video_tx,
                None,
                Duration::from_secs(10),
                Duration::from_millis(10),
                move |_cfg, _extras| {
                    Ok(KernelWaitTimeoutPipeline {
                        polls: Arc::clone(&polls_bg),
                    })
                },
            );
        });
        while polls.load(Ordering::SeqCst) < 4 && t0.elapsed() < Duration::from_millis(500) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let elapsed_4_polls = t0.elapsed();
        control.stop();
        handle.join().expect("kernel timeout loop exits cleanly");
        assert!(
            polls.load(Ordering::SeqCst) >= 4,
            "expected >=4 polls without blind 8ms sleeps"
        );
        // 4 x 2ms simulated kernel waits = ~8ms; if an extra 8ms pacer sleep were added per
        // timeout, 4 iterations would take >= 32-40ms!
        assert!(
            elapsed_4_polls < Duration::from_millis(28),
            "kernel-wait timeouts must NOT incur redundant 8ms pacer sleeps (took {elapsed_4_polls:?})"
        );

        // 2. High-refresh display (144Hz always-ready source) streaming at target_fps=60 MUST be
        //    strictly paced to ~16.67ms/frame (zero 100fps burst drift).
        struct HighRefresh144HzPipeline {
            gop_id: u32,
            frame_id: u32,
        }
        impl CapturePipelineOps for HighRefresh144HzPipeline {
            fn active_dimensions(&self) -> (u16, u16) {
                (1920, 1080)
            }
            fn active_codec(&self) -> VideoCodec {
                VideoCodec::H264
            }
            fn active_color_profile(&self) -> CaptureColorProfile {
                CaptureColorProfile::Sdr8Bit420Bt709
            }
            fn is_ten_bit(&self) -> bool {
                false
            }
            fn is_hardware_encoder(&self) -> bool {
                true
            }
            fn is_gpu_zero_copy(&self) -> bool {
                true
            }
            fn set_hide_cursor(&mut self, _hide: bool) {}
            fn set_bitrate_kbps(&mut self, _kbps: u32) {}
            fn poll_queued_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
                Ok(None)
            }
            fn poll_encoded_frame(
                &mut self,
                force_keyframe: bool,
            ) -> Result<Option<EncodedVideoFrame>> {
                let payload = if force_keyframe || self.frame_id == 0 {
                    Bytes::from_static(b"\x00\x00\x00\x01\x65idr")
                } else {
                    Bytes::from_static(b"\x00\x00\x00\x01\x41pframe")
                };
                let pts_us = u64::from(self.frame_id) * 16_666;
                let header = make_video_header(
                    &mut self.gop_id,
                    &mut self.frame_id,
                    pts_us,
                    1920,
                    1080,
                    VideoCodec::H264,
                    &payload,
                );
                Ok(Some(EncodedVideoFrame {
                    header,
                    payload,
                    encode_us: 100,
                    acquired_at: None,
                }))
            }
            fn capture_still_raw_into(
                &mut self,
                _out_buf: &mut Vec<u8>,
            ) -> Result<Option<(u32, u32, usize, u32)>> {
                Ok(None)
            }
        }

        let control_60 = CaptureControl::new(60, 20_000, false);
        let (video_tx60, mut video_rx60) = tokio::sync::mpsc::channel(32);
        let ctrl60_bg = Arc::clone(&control_60);
        let handle_60 = std::thread::spawn(move || {
            run_capture_loop_with_factory(
                CaptureConfig {
                    fps: 60,
                    ..CaptureConfig::default()
                },
                CaptureExtras::default(),
                ctrl60_bg,
                video_tx60,
                None,
                Duration::from_secs(10),
                Duration::from_millis(10),
                move |_cfg, _extras| {
                    Ok(HighRefresh144HzPipeline {
                        gop_id: 0,
                        frame_id: 0,
                    })
                },
            );
        });

        let mut received_times = Vec::with_capacity(6);
        let deadline = Instant::now() + Duration::from_secs(2);
        while received_times.len() < 6 && Instant::now() < deadline {
            if let Ok(_f) = video_rx60.try_recv() {
                received_times.push(Instant::now());
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        control_60.stop();
        handle_60.join().expect("60fps paced loop exits cleanly");
        assert_eq!(received_times.len(), 6);
        let span_5_intervals = received_times[5].duration_since(received_times[0]);
        // 5 intervals at 60fps = 83.33ms. Allow timer jitter margin [65ms, 180ms] — critically,
        // NOT the ~40-50ms burst that happened when capping post-emit wait to a single 8ms slice!
        assert!(
            span_5_intervals >= Duration::from_millis(65),
            "144Hz source at 60fps target must be paced to ~16.67ms/frame (5 intervals took {span_5_intervals:?})"
        );
    }

    #[test]
    fn advance_deadline_after_frame_emit_locks_60hz_vsync_and_preserves_144hz_cap() {
        use std::time::{Duration, Instant};

        let t0 = Instant::now();
        let budget_60 = Duration::from_micros(16_666);

        // 1. 144Hz always-ready source capped at 60fps (`waited_for_frame = false`):
        //    even with 1ms timer wake jitter, advance strictly by `next_deadline + budget_60`.
        let next_1 = advance_deadline_after_frame_emit(
            t0 + budget_60,
            t0 + budget_60 + Duration::from_millis(1),
            budget_60,
            false,
        );
        assert_eq!(next_1, t0 + budget_60 * 2);

        // If the thread stalled > 1 full frame, clamp forward instead of bursting back-to-back.
        let stalled_at = t0 + budget_60 * 3;
        let next_stalled =
            advance_deadline_after_frame_emit(t0 + budget_60, stalled_at, budget_60, false);
        assert_eq!(next_stalled, stalled_at + budget_60);

        // 2. 60Hz / 59.94Hz DXGI VSync source after a kernel wait or timeout (`waited_for_frame = true`):
        //    phase-lock to `frame_acquired_at + 72% * budget` (~12.0ms at 60fps: filters 8.33ms
        //    120Hz double-frames while giving ~4.67ms catch-up headroom after slipped 60fps frames).
        let acquired_after_timeout = t0 + Duration::from_millis(25);
        let next_vsync_wake = advance_deadline_after_frame_emit(
            t0 + budget_60,
            acquired_after_timeout,
            budget_60,
            true,
        );
        assert_eq!(
            next_vsync_wake,
            acquired_after_timeout + (budget_60.saturating_mul(72) / 100)
        );

        // 3. 120Hz budget scales proportionally to `72% * budget_120` (~6.0ms).
        let budget_120 = Duration::from_micros(8_333);
        let next_120 = advance_deadline_after_frame_emit(t0, t0, budget_120, true);
        assert_eq!(next_120, t0 + (budget_120.saturating_mul(72) / 100));
    }

    #[test]
    fn windows_capture_120hz_vdd_60fps_jittered_vsync_and_800kbps_floor_alignment() {
        use std::time::{Duration, Instant};

        // 1) Unified 800 kbps encoder floor: CaptureControl must NOT clamp 800..1999 kbps up to 2000.
        let ctrl = CaptureControl::new(60, 1_200, true);
        assert_eq!(
            ctrl.target_bitrate_kbps(),
            1_200,
            "CaptureControl::new clamped 1200 kbps up to {}",
            ctrl.target_bitrate_kbps()
        );
        ctrl.set_target_bitrate_kbps(850);
        assert_eq!(
            ctrl.target_bitrate_kbps(),
            850,
            "CaptureControl::set_target_bitrate_kbps clamped 850 kbps up to {}",
            ctrl.target_bitrate_kbps()
        );

        // 2) 120Hz VDD (8.333ms VSync) running a 60fps game that occasionally slips 0.2ms onto
        //    VSync #3 (25.0ms) and catches up on VSync #4 (33.33ms, delta=8.33ms) or #5 (41.67ms):
        //    after AcquireNextFrame(8ms) times out (`waited_for_frame = true`), capture must NOT
        //    sleep past the 33.33ms/41.67ms catch-up VSync and drop 20% of frames!
        let t0 = Instant::now();
        let budget_60 = Duration::from_micros(16_667);
        let vsync_120_us = 8_333u64;
        // Build 60 game present timestamps quantized onto 120Hz VSync ticks:
        // every 4th frame slips +1 VSync (25.0ms) and the next frame arrives 16.67ms or 8.33ms later.
        let mut present_us = Vec::with_capacity(60);
        let mut cur_tick = 2u64;
        for i in 0..60u64 {
            present_us.push(cur_tick * vsync_120_us);
            cur_tick += if i % 4 == 1 {
                3 // 25.0ms slip
            } else if i % 4 == 2 {
                1 // 8.33ms catch-up VSync
            } else {
                2 // nominal 16.67ms
            };
        }

        // Simulate deterministic capture loop (AcquireNextFrame(8ms), 1.0ms encode, advance_deadline).
        let mut sim_now_us = 0u64;
        let mut next_deadline_us = 0u64;
        let mut last_captured_idx: Option<usize> = None;
        let mut captured_count = 0usize;
        let mut waited_since_emit = false;
        let end_us = *present_us.last().unwrap() + 20_000;

        while sim_now_us < end_us {
            let tick_us = sim_now_us;
            let max_dl = tick_us + budget_60.as_micros() as u64;
            if next_deadline_us > max_dl {
                next_deadline_us = max_dl;
            }
            // Find newest present_us <= tick_us + 8_000 that hasn't been captured yet.
            let next_unseen_start = last_captured_idx.map_or(0, |i| i + 1);
            let wait_end_us = tick_us + 8_000;
            if let Some(latest_ready) = (next_unseen_start..present_us.len())
                .rev()
                .find(|&idx| present_us[idx] <= tick_us)
            {
                // Frame was already waiting (0ms acquire wait).
                last_captured_idx = Some(latest_ready);
                captured_count += 1;
                let encode_done_us = tick_us + 1_000;
                let waited = waited_since_emit;
                waited_since_emit = false;
                let nd = advance_deadline_after_frame_emit(
                    t0 + Duration::from_micros(next_deadline_us),
                    t0 + Duration::from_micros(tick_us),
                    budget_60,
                    waited,
                );
                next_deadline_us = nd.saturating_duration_since(t0).as_micros() as u64;
                sim_now_us = encode_done_us.max(next_deadline_us);
            } else if let Some(arriving_idx) =
                (next_unseen_start..present_us.len()).find(|&idx| present_us[idx] <= wait_end_us)
            {
                // WDDM woke AcquireNextFrame(8ms) at exact present edge!
                let wake_us = present_us[arriving_idx];
                last_captured_idx = Some(arriving_idx);
                captured_count += 1;
                let encode_done_us = wake_us + 1_000;
                let waited = waited_since_emit || (wake_us - tick_us) > 1_000;
                waited_since_emit = false;
                let nd = advance_deadline_after_frame_emit(
                    t0 + Duration::from_micros(next_deadline_us),
                    t0 + Duration::from_micros(wake_us),
                    budget_60,
                    waited,
                );
                next_deadline_us = nd.saturating_duration_since(t0).as_micros() as u64;
                sim_now_us = encode_done_us.max(next_deadline_us);
            } else {
                // Timed out after 8ms kernel wait.
                sim_now_us = wait_end_us;
                waited_since_emit = true;
            }
        }

        assert!(
            captured_count >= 58,
            "120Hz VDD + 60fps jittered VSync coalesced/dropped frames: captured {captured_count}/60 (< 58)"
        );
    }

    #[test]
    fn dxgi_60hz_vsync_after_kernel_timeout_holds_near_60fps_without_double_pacing() {
        use std::sync::atomic::AtomicUsize;
        use std::time::{Duration, Instant};

        // Simulate a 60Hz virtual display (16.667ms VSync period, 3ms NVENC encode) whose first
        // VSync starts 11ms after loop start — guaranteeing an initial 8ms `TimedOutAfterWait`
        // followed by steady 60Hz presents.
        struct Virtual60HzDxgiPipeline {
            first_vsync: Instant,
            emitted_idx: u32,
            gop_id: u32,
            frame_id: u32,
            timeouts: Arc<AtomicUsize>,
        }

        impl CapturePipelineOps for Virtual60HzDxgiPipeline {
            fn active_dimensions(&self) -> (u16, u16) {
                (2560, 1440)
            }
            fn active_codec(&self) -> VideoCodec {
                VideoCodec::Hevc
            }
            fn active_color_profile(&self) -> CaptureColorProfile {
                CaptureColorProfile::Sdr8Bit420Bt709
            }
            fn is_ten_bit(&self) -> bool {
                false
            }
            fn is_hardware_encoder(&self) -> bool {
                true
            }
            fn is_gpu_zero_copy(&self) -> bool {
                true
            }
            fn set_hide_cursor(&mut self, _hide: bool) {}
            fn set_bitrate_kbps(&mut self, _kbps: u32) {}
            fn poll_queued_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
                Ok(None)
            }
            fn poll_encoded_frame(
                &mut self,
                _force_keyframe: bool,
            ) -> Result<Option<EncodedVideoFrame>> {
                Ok(None)
            }
            fn poll_encoded_frame_with_wait_info(
                &mut self,
                force_keyframe: bool,
            ) -> Result<(Option<EncodedVideoFrame>, bool)> {
                let vsync_at =
                    self.first_vsync + Duration::from_micros(u64::from(self.emitted_idx) * 16_667);
                let now = Instant::now();
                if let Some(until_vsync) = vsync_at.checked_duration_since(now) {
                    if until_vsync > Duration::from_millis(8) {
                        std::thread::sleep(Duration::from_millis(8));
                        self.timeouts.fetch_add(1, Ordering::SeqCst);
                        return Ok((None, true));
                    }
                    std::thread::sleep(until_vsync);
                }
                let encode_start = Instant::now();
                std::thread::sleep(Duration::from_millis(3));
                let encode_us = encode_start.elapsed().as_micros() as u64;
                self.emitted_idx += 1;

                let payload = if force_keyframe || self.frame_id == 0 {
                    Bytes::from_static(b"\x00\x00\x00\x01\x26\x01idr")
                } else {
                    Bytes::from_static(b"\x00\x00\x00\x01\x02\x01pframe")
                };
                let pts_us = u64::from(self.emitted_idx) * 16_667;
                let header = make_video_header(
                    &mut self.gop_id,
                    &mut self.frame_id,
                    pts_us,
                    2560,
                    1440,
                    VideoCodec::Hevc,
                    &payload,
                );
                Ok((
                    Some(EncodedVideoFrame {
                        header,
                        payload,
                        encode_us,
                        acquired_at: None,
                    }),
                    false,
                ))
            }
            fn capture_still_raw_into(
                &mut self,
                _out_buf: &mut Vec<u8>,
            ) -> Result<Option<(u32, u32, usize, u32)>> {
                Ok(None)
            }
        }

        let control = CaptureControl::new(60, 50_000, false);
        let (video_tx, mut video_rx) = tokio::sync::mpsc::channel(32);
        let timeouts = Arc::new(AtomicUsize::new(0));
        let timeouts_bg = Arc::clone(&timeouts);
        let ctrl_bg = Arc::clone(&control);
        let first_vsync = Instant::now() + Duration::from_millis(11);
        let handle = std::thread::spawn(move || {
            run_capture_loop_with_factory(
                CaptureConfig {
                    fps: 60,
                    ..CaptureConfig::default()
                },
                CaptureExtras::default(),
                ctrl_bg,
                video_tx,
                None,
                Duration::from_secs(10),
                Duration::from_millis(10),
                move |_cfg, _extras| {
                    Ok(Virtual60HzDxgiPipeline {
                        first_vsync,
                        emitted_idx: 0,
                        gop_id: 0,
                        frame_id: 0,
                        timeouts: Arc::clone(&timeouts_bg),
                    })
                },
            );
        });

        let mut received_times = Vec::with_capacity(10);
        let deadline = Instant::now() + Duration::from_secs(2);
        while received_times.len() < 10 && Instant::now() < deadline {
            if let Ok(_f) = video_rx.try_recv() {
                received_times.push(Instant::now());
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        control.stop();
        handle
            .join()
            .expect("60Hz VSync capture loop exits cleanly");

        assert_eq!(received_times.len(), 10);
        let span_9_intervals = received_times[9].duration_since(received_times[0]);
        // 9 intervals at 60Hz = 150ms. Double-pacing after timeout would stall into ~240-300ms.
        assert!(
            span_9_intervals < Duration::from_millis(220),
            "60Hz VSync loop must stay near 60fps after initial kernel timeout (9 intervals took {span_9_intervals:?}, timeouts={})",
            timeouts.load(Ordering::SeqCst)
        );
        assert!(
            timeouts.load(Ordering::SeqCst) <= 2,
            "60Hz VSync phase-lock should not suffer recurring 8ms kernel timeouts (got {})",
            timeouts.load(Ordering::SeqCst)
        );
    }

    #[test]
    fn capture_reopen_policy_classifies_transient_dxgi_switch_errors_and_target_resolution() {
        use crate::display::MonitorDescriptor;
        use std::time::Duration;

        // 1. All transient DXGI / WGC display-switch errors trigger immediate pipeline reopen.
        for msg in [
            "WGC capture ContentSize changed from 1920x1080 to 1080x1920",
            "DXGI_ERROR_ACCESS_LOST: DXGI Desktop Duplication access lost",
            "DXGI_ERROR_DEVICE_REMOVED: GPU/IddCx adapter removed",
            "DXGI_ERROR_DEVICE_RESET: adapter reset",
            "DXGI_ERROR_NOT_FOUND: output disappeared during display switch",
            "DXGI_ERROR_NOT_CURRENTLY_AVAILABLE: output transiently busy",
            "DXGI_ERROR_INVALID_CALL: duplication invalidated",
            "DXGI_ERROR_SESSION_DISCONNECTED: desktop switched",
            "DXGI_ERROR_UNSUPPORTED: format transition",
            "E_ACCESSDENIED: desktop access transiently denied",
            "HRESULT 0x887A0026 during acquire",
            "HRESULT 0x80070005 during switch",
        ] {
            let err = anyhow::anyhow!(msg);
            assert!(
                is_immediate_pipeline_reopen_error(&err),
                "expected immediate reopen classification for: {msg}"
            );
        }
        assert!(!is_immediate_pipeline_reopen_error(&anyhow::anyhow!(
            "transient encoder queue busy"
        )));

        // 2. Progressive bounded reopen delay ramps 80 -> 150 -> 250 -> 300ms and respects base cap.
        assert_eq!(
            capture_recover_delay(1, CAPTURE_RECOVER_DELAY),
            Duration::from_millis(80)
        );
        assert_eq!(
            capture_recover_delay(2, CAPTURE_RECOVER_DELAY),
            Duration::from_millis(150)
        );
        assert_eq!(
            capture_recover_delay(3, CAPTURE_RECOVER_DELAY),
            Duration::from_millis(250)
        );
        assert_eq!(
            capture_recover_delay(5, CAPTURE_RECOVER_DELAY),
            Duration::from_millis(300)
        );
        assert_eq!(
            capture_recover_delay(1, Duration::from_millis(10)),
            Duration::from_millis(10)
        );

        // 3. Static DXGI initial-frame bootstrap triggers ONLY when no first frame exists yet.
        assert!(!dxgi_should_bootstrap_initial_frame(false, 0));
        assert!(!dxgi_should_bootstrap_initial_frame(
            false,
            DXGI_STATIC_BOOTSTRAP_TIMEOUT_THRESHOLD - 1
        ));
        assert!(dxgi_should_bootstrap_initial_frame(
            false,
            DXGI_STATIC_BOOTSTRAP_TIMEOUT_THRESHOLD
        ));
        assert!(!dxgi_should_bootstrap_initial_frame(
            true,
            DXGI_STATIC_BOOTSTRAP_TIMEOUT_THRESHOLD + 50
        ));

        // 4. Target resolution state machine: strict no-leak -> virtual rebind -> physical fallback.
        let primary = MonitorDescriptor {
            device_name: r"\\.\DISPLAY1".into(),
            adapter_string: "Primary Physical".into(),
            is_primary: true,
            is_virtual: false,
            left: 0,
            top: 0,
            width: 2560,
            height: 1440,
            scale: 1,
            refresh_hz: 144,
        };
        let virt_renumbered = MonitorDescriptor {
            device_name: r"\\.\DISPLAY3".into(),
            adapter_string: "SudoMaker Virtual Display".into(),
            is_primary: false,
            is_virtual: true,
            left: 2560,
            top: 0,
            width: 1920,
            height: 1080,
            scale: 1,
            refresh_hz: 120,
        };
        // Strict window while DISPLAY2 is missing: returns None (never leaks DISPLAY1!).
        assert_eq!(
            resolve_target_monitor_from_list(
                &[primary.clone(), virt_renumbered.clone()],
                true,
                Some(r"\\.\DISPLAY2"),
                false,
                false,
            ),
            None
        );
        // Rebind stage picks live renumbered DISPLAY3.
        assert_eq!(
            resolve_target_monitor_from_list(
                &[primary.clone(), virt_renumbered],
                true,
                Some(r"\\.\DISPLAY2"),
                true,
                false,
            ),
            Some((r"\\.\DISPLAY3".to_string(), true))
        );
        // Physical fallback stage when all virtual displays vanished picks primary DISPLAY1.
        assert_eq!(
            resolve_target_monitor_from_list(
                std::slice::from_ref(&primary),
                true,
                Some(r"\\.\DISPLAY2"),
                true,
                true,
            ),
            Some((r"\\.\DISPLAY1".to_string(), false))
        );
        assert_eq!(capture_target_fallback_stage(5, true, true), (false, false));
        assert_eq!(
            capture_target_fallback_stage(CAPTURE_TARGET_REBIND_ATTEMPT, true, true),
            (true, false)
        );
        assert_eq!(
            capture_target_fallback_stage(CAPTURE_PHYSICAL_FALLBACK_ATTEMPT, true, true),
            (true, true)
        );
    }

    #[tokio::test]
    async fn capture_loop_recovers_from_dxgi_loss_rebinds_vdd_and_falls_back_to_physical() {
        use std::sync::atomic::AtomicUsize;
        use std::time::Duration;

        struct SwitchRecoveryPipeline {
            phase: usize,
            step: usize,
            dev_name: String,
            is_virtual: bool,
            dims: (u16, u16),
            gop_id: u32,
            frame_id: u32,
        }

        impl CapturePipelineOps for SwitchRecoveryPipeline {
            fn active_dimensions(&self) -> (u16, u16) {
                self.dims
            }
            fn active_codec(&self) -> VideoCodec {
                VideoCodec::H264
            }
            fn active_color_profile(&self) -> CaptureColorProfile {
                CaptureColorProfile::Sdr8Bit420Bt709
            }
            fn is_ten_bit(&self) -> bool {
                false
            }
            fn is_hardware_encoder(&self) -> bool {
                false
            }
            fn is_gpu_zero_copy(&self) -> bool {
                false
            }
            fn active_target_info(&self) -> (Option<String>, bool) {
                (Some(self.dev_name.clone()), self.is_virtual)
            }
            fn set_hide_cursor(&mut self, _hide: bool) {}
            fn set_bitrate_kbps(&mut self, _kbps: u32) {}
            fn poll_queued_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
                Ok(None)
            }
            fn poll_encoded_frame(
                &mut self,
                force_keyframe: bool,
            ) -> Result<Option<EncodedVideoFrame>> {
                self.step += 1;
                if self.step == 1 {
                    assert!(
                        force_keyframe,
                        "phase {} pipeline start/recovery must force an immediate IDR keyframe",
                        self.phase
                    );
                    let payload = Bytes::from_static(b"\x00\x00\x00\x01\x65idr-frame");
                    let header = make_video_header(
                        &mut self.gop_id,
                        &mut self.frame_id,
                        (self.phase as u64) * 100_000,
                        self.dims.0,
                        self.dims.1,
                        VideoCodec::H264,
                        &payload,
                    );
                    return Ok(Some(EncodedVideoFrame {
                        header,
                        payload,
                        encode_us: 100,
                        acquired_at: None,
                    }));
                }
                match self.phase {
                    1 => anyhow::bail!(
                        "DXGI_ERROR_DEVICE_REMOVED: virtual display reset during switch"
                    ),
                    2 => anyhow::bail!("DXGI_ERROR_NOT_FOUND: virtual display detached"),
                    _ => Ok(None),
                }
            }
            fn capture_still_raw_into(
                &mut self,
                _out_buf: &mut Vec<u8>,
            ) -> Result<Option<(u32, u32, usize, u32)>> {
                Ok(None)
            }
        }

        let control = CaptureControl::new(60, 20_000, false);
        let (video_tx, mut video_rx) = tokio::sync::mpsc::channel(16);
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
        let phase_counter = Arc::new(AtomicUsize::new(0));
        let phase_bg = Arc::clone(&phase_counter);
        let ctrl_bg = Arc::clone(&control);

        let handle = std::thread::spawn(move || {
            run_capture_loop_with_factory_and_events(
                CaptureConfig {
                    width: 1920,
                    height: 1080,
                    fps: 60,
                    bitrate_kbps: 20_000,
                    codec: VideoCodec::H264,
                    prefer_virtual_display: true,
                    hide_cursor: false,
                },
                CaptureExtras {
                    target_device_name: Some(r"\\.\DISPLAY2".to_string()),
                    ..CaptureExtras::default()
                },
                ctrl_bg,
                video_tx,
                None,
                Some(event_tx),
                Duration::from_secs(10),
                Duration::from_millis(5),
                move |_cfg, extras| {
                    let cur = phase_bg.load(Ordering::SeqCst);
                    match cur {
                        0 => {
                            // Initial start on DISPLAY2 succeeds.
                            phase_bg.store(1, Ordering::SeqCst);
                            Ok(SwitchRecoveryPipeline {
                                phase: 1,
                                step: 0,
                                dev_name: r"\\.\DISPLAY2".to_string(),
                                is_virtual: true,
                                dims: (1920, 1080),
                                gop_id: 0,
                                frame_id: 0,
                            })
                        }
                        1 => {
                            // DISPLAY2 disappeared & renumbered to DISPLAY3; wait until rebind enabled!
                            if !extras.allow_virtual_rebind {
                                anyhow::bail!("no active target monitor found for capture");
                            }
                            phase_bg.store(2, Ordering::SeqCst);
                            Ok(SwitchRecoveryPipeline {
                                phase: 2,
                                step: 0,
                                dev_name: r"\\.\DISPLAY3".to_string(),
                                is_virtual: true,
                                dims: (1260, 2800),
                                gop_id: 0,
                                frame_id: 0,
                            })
                        }
                        _ => {
                            // All virtual displays gone; wait until physical fallback enabled!
                            if !extras.allow_physical_fallback {
                                anyhow::bail!("no active target monitor found for capture");
                            }
                            phase_bg.store(3, Ordering::SeqCst);
                            Ok(SwitchRecoveryPipeline {
                                phase: 3,
                                step: 0,
                                dev_name: r"\\.\DISPLAY1".to_string(),
                                is_virtual: false,
                                dims: (2560, 1440),
                                gop_id: 0,
                                frame_id: 0,
                            })
                        }
                    }
                },
            );
        });

        let mut idrs = Vec::new();
        for _ in 0..3 {
            let f = tokio::time::timeout(Duration::from_secs(10), video_rx.recv())
                .await
                .expect("recovered IDR timeout")
                .expect("video channel stayed open");
            assert!(f.header.is_keyframe());
            idrs.push(f);
        }

        let ev1 = tokio::time::timeout(Duration::from_secs(2), event_rx.recv())
            .await
            .expect("rebind event timeout")
            .expect("rebind event");
        let ev2 = tokio::time::timeout(Duration::from_secs(2), event_rx.recv())
            .await
            .expect("fallback event timeout")
            .expect("fallback event");

        control.stop();
        handle.join().expect("capture loop exits cleanly");

        // Monotonic GOP & frame IDs across every display-switch/recovery transition!
        assert_eq!((idrs[0].header.gop_id, idrs[0].header.frame_id), (1, 1));
        assert_eq!((idrs[0].header.width, idrs[0].header.height), (1920, 1080));
        assert_eq!((idrs[1].header.gop_id, idrs[1].header.frame_id), (2, 2));
        assert_eq!((idrs[1].header.width, idrs[1].header.height), (1260, 2800));
        assert_eq!((idrs[2].header.gop_id, idrs[2].header.frame_id), (3, 3));
        assert_eq!((idrs[2].header.width, idrs[2].header.height), (2560, 1440));

        assert_eq!(
            ev1,
            CaptureTargetEvent::ReboundVirtual {
                device_name: r"\\.\DISPLAY3".to_string(),
                width: 1260,
                height: 2800,
            }
        );
        assert!(matches!(
            ev2,
            CaptureTargetEvent::FallbackPhysical {
                device_name: Some(ref dev),
                width: 2560,
                height: 1440,
                ..
            } if dev == r"\\.\DISPLAY1"
        ));
    }

    #[test]
    fn ensure_capture_thread_desktop_for_start_propagates_switch_error_and_forbids_capture() {
        // Non-SYSTEM interactive host does not attempt input-desktop switch.
        let mut called = false;
        let res = ensure_capture_thread_desktop_for_start(false, || {
            called = true;
            Err(crate::lock_screen::DesktopSwitchError::AccessDenied)
        });
        assert!(res.is_ok());
        assert!(!called);

        // LocalSystem capture thread MUST fail closed if desktop switching fails (never ignore err).
        let err = ensure_capture_thread_desktop_for_start(true, || {
            Err(crate::lock_screen::DesktopSwitchError::SetThreadDesktopFailed("err=170".into()))
        })
        .expect_err("desktop switch failure must abort capture start");
        assert!(
            err.to_string()
                .contains("capture thread desktop switch failed")
        );

        // LocalSystem succeeds when desktop switch attaches cleanly.
        assert!(
            ensure_capture_thread_desktop_for_start(true, || Ok("Default".to_string())).is_ok()
        );
    }

    #[test]
    fn encode_resolution_ladder_fast_bpp_hysteresis_downscales_without_loss_and_recovers_12s() {
        let mut ladder = EncodeResolutionLadder::new(2560, 1600);
        assert_eq!(ladder.rungs(), &[2560, 1920, 1600, 1280]);
        assert_eq!(ladder.current_dimensions(), (2560, 1600));

        let t0 = std::time::Instant::now();
        // Healthy link with bitrate_reduced == true must NOT downscale.
        assert!(ladder.on_sample(t0, false, true, true).is_none());
        assert!(
            ladder
                .on_sample(t0 + std::time::Duration::from_secs(10), false, true, true)
                .is_none()
        );
        // Congestion without reduced bitrate must NOT downscale.
        assert!(ladder.on_sample(t0, true, false, false).is_none());
        assert!(
            ladder
                .on_sample(t0 + std::time::Duration::from_secs(10), true, false, false)
                .is_none()
        );
        assert_eq!(ladder.current_dimensions(), (2560, 1600));

        // Low-BPP starved link (bitrate_reduced=true, healthy=false) downscales in 2.5s WITHOUT
        // waiting for loss >= 3% (`congested == false`)!
        assert!(ladder.on_sample(t0, false, true, false).is_none());
        assert!(
            ladder
                .on_sample(
                    t0 + std::time::Duration::from_millis(2_400),
                    false,
                    true,
                    false
                )
                .is_none()
        );
        let step1 = ladder.on_sample(
            t0 + std::time::Duration::from_millis(2_500),
            false,
            true,
            false,
        );
        assert_eq!(step1, Some((1920, 1200, true)));
        assert_eq!(ladder.current_long_edge(), 1920);

        // Anti-thrash 12s cooldown prevents 6 back-to-back MFT restarts in 63s on WAN policers.
        let t1 = t0 + std::time::Duration::from_millis(2_500);
        assert!(ladder.on_sample(t1, true, true, false).is_none());
        assert!(
            ladder
                .on_sample(
                    t1 + RESOLUTION_RESTART_COOLDOWN - std::time::Duration::from_millis(100),
                    true,
                    true,
                    false
                )
                .is_none(),
            "restart cooldown prevents immediate back-to-back restarts"
        );
        assert_eq!(
            ladder.on_sample(t1 + RESOLUTION_RESTART_COOLDOWN, true, true, false),
            Some((1600, 1000, true))
        );

        let t2 = t1 + RESOLUTION_RESTART_COOLDOWN;
        assert!(ladder.on_sample(t2, true, true, false).is_none());
        assert_eq!(
            ladder.on_sample(t2 + RESOLUTION_RESTART_COOLDOWN, true, true, false),
            Some((1280, 800, true))
        );
        // Floor holds at 1280.
        let t3 = t2 + RESOLUTION_RESTART_COOLDOWN;
        assert!(
            ladder
                .on_sample(t3 + RESOLUTION_RESTART_COOLDOWN, true, true, false)
                .is_none()
        );

        // Conservative 12s upscale hysteresis prevents oscillation on flaky links.
        let th = t3 + RESOLUTION_RESTART_COOLDOWN;
        assert!(ladder.on_sample(th, false, false, true).is_none());
        assert!(
            ladder
                .on_sample(
                    th + std::time::Duration::from_millis(11_900),
                    false,
                    false,
                    true
                )
                .is_none()
        );
        assert_eq!(
            ladder.on_sample(th + std::time::Duration::from_secs(12), false, false, true),
            Some((1600, 1000, false))
        );

        // Direct BppDrsController integration: steps FPS 60 -> 30 BEFORE spatial 2560 -> 1920,
        // and never downscales static text!
        ladder.reset_base(2560, 1600);
        ladder.set_base_fps(60);
        let tb = std::time::Instant::now();
        // Static text at 1500 kbps stays native 2560x1600.
        assert!(ladder.on_bpp_sample(tb, 1_500, true).is_none());
        assert!(
            ladder
                .on_bpp_sample(tb + std::time::Duration::from_secs(10), 1_500, true)
                .is_none()
        );
        assert_eq!(ladder.current_dimensions(), (2560, 1600));

        // Active motion at 2_000 kbps: 2.5s drops FPS 60 -> 30 (native res), +3s drops 2560 -> 1920!
        assert!(ladder.on_bpp_sample(tb, 2_000, false).is_none());
        let fps_step =
            ladder.on_bpp_sample(tb + std::time::Duration::from_millis(2_500), 2_000, false);
        assert!(
            fps_step.is_none(),
            "first BPP step drops FPS 60->30 before spatial"
        );
        assert_eq!(ladder.last_bpp_advice().unwrap().target_fps, 30);
        let spatial_step =
            ladder.on_bpp_sample(tb + std::time::Duration::from_millis(5_000), 2_000, false);
        assert!(spatial_step.is_some());
        let (nw, nh, adv, stepped_down) = spatial_step.unwrap();
        assert_eq!((nw, nh), (1920, 1200));
        assert_eq!(adv.target_fps, 30);
        assert!(stepped_down);

        // reset_base cleanly replaces orientation/base dims.
        ladder.reset_base(2240, 1034);
        assert_eq!(ladder.base_dimensions(), (2240, 1034));
        assert_eq!(ladder.current_dimensions(), (2240, 1034));
        assert!(!ladder.is_downscaled());
    }

    #[test]
    fn scale_bgra_nearest_fixed16_and_gpu_preferred_jpeg_fallback_behave_cleanly() {
        // 4x2 BGRA with padded stride (20 bytes/row) downscaled to 2x1 via 16.16 fixed-point.
        let mut src = vec![0u8; 20 * 2];
        // Pixel (0,0) = [10, 20, 30, 128], Pixel (2,0) = [40, 50, 60, 200]
        src[0..4].copy_from_slice(&[10, 20, 30, 128]);
        src[8..12].copy_from_slice(&[40, 50, 60, 200]);

        let preserve_a = scale_bgra_nearest_fixed16(&src, 4, 2, 20, 2, 1, false).unwrap();
        assert_eq!(preserve_a, vec![10, 20, 30, 128, 40, 50, 60, 200]);

        let opaque_a = scale_bgra_nearest_fixed16(&src, 4, 2, 20, 2, 1, true).unwrap();
        assert_eq!(opaque_a, vec![10, 20, 30, 255, 40, 50, 60, 255]);

        // GPU-preferred JPEG capture skips GDI completely when GPU scaler succeeds.
        let (gw, gh, gbytes) = capture_display_jpeg_with_gpu_preferred(
            (0, 0, 3840, 2160),
            1280,
            0.8,
            |_bounds, max_w| {
                assert_eq!(max_w, 1280);
                Some((1280, 720, vec![0x55; 1280 * 720 * 4]))
            },
            |_bounds| panic!("GDI fallback must not run when GPU scaler succeeded"),
            |_buf, w, h, _, _| {
                assert_eq!((w, h), (1280, 720));
                Ok(vec![0xFF, 0xD8, 0x01, 0xFF, 0xD9])
            },
        )
        .unwrap();
        assert_eq!((gw, gh), (1280, 720));
        assert_eq!(gbytes, vec![0xFF, 0xD8, 0x01, 0xFF, 0xD9]);

        // Falls back cleanly to GDI when idle (GPU returns None).
        let mut gdi_called = false;
        let (fw, fh, _) = capture_display_jpeg_with_gpu_preferred(
            (0, 0, 1920, 1080),
            1280,
            0.8,
            |_, _| None,
            |_bounds| {
                gdi_called = true;
                Ok((1920, 1080, vec![0x22; 1920 * 1080 * 4]))
            },
            |_buf, w, h, _, _| {
                assert_eq!((w, h), (1280, 720));
                Ok(vec![0xFF, 0xD8, 0x02, 0xFF, 0xD9])
            },
        )
        .unwrap();
        assert!(gdi_called);
        assert_eq!((fw, fh), (1280, 720));
    }

    #[test]
    fn capture_ingress_pacer_backpressure_skips_above_38ms_caps_at_120ms_and_never_skips_idr() {
        // Pure predicate checks matching macOS CapturePipeline.shouldSkipIngressForPacerBackpressure.
        assert!(!should_skip_capture_ingress_for_pacer(
            38,
            false,
            std::time::Duration::from_millis(16)
        ));
        assert!(should_skip_capture_ingress_for_pacer(
            39,
            false,
            std::time::Duration::from_millis(16)
        ));
        assert!(should_skip_capture_ingress_for_pacer(
            90,
            false,
            std::time::Duration::from_millis(119)
        ));
        // Capped at 120ms: must emit a frame once 120ms has elapsed since last encode.
        assert!(!should_skip_capture_ingress_for_pacer(
            90,
            false,
            std::time::Duration::from_millis(120)
        ));
        // Forced IDR is NEVER skipped regardless of pacer queue delay.
        assert!(!should_skip_capture_ingress_for_pacer(
            500,
            true,
            std::time::Duration::from_millis(5)
        ));

        // FPS-adaptive gate: at 30fps (2 Mbps WAN), a single-frame 60ms pacer drain must NOT
        // skip capture ingress (threshold=75ms), while genuine backlog (>75ms) still skips and
        // releases after 67ms (>= 15 fps floor instead of 8.1 fps).
        assert_eq!(pacer_backpressure_skip_threshold_ms(60), 38);
        assert_eq!(pacer_backpressure_skip_threshold_ms(30), 75);
        assert!(!should_skip_capture_ingress_for_pacer_for_fps(
            60,
            false,
            std::time::Duration::from_millis(33),
            30
        ));
        assert!(should_skip_capture_ingress_for_pacer_for_fps(
            80,
            false,
            std::time::Duration::from_millis(33),
            30
        ));
        assert!(!should_skip_capture_ingress_for_pacer_for_fps(
            80,
            false,
            std::time::Duration::from_millis(67),
            30
        ));
        assert!(should_skip_capture_ingress_for_pacer_for_fps(
            45,
            false,
            std::time::Duration::from_millis(16),
            60
        ));
        assert!(!should_skip_capture_ingress_for_pacer_for_fps(
            45,
            false,
            std::time::Duration::from_millis(67),
            60
        ));

        // Live capture loop test: verify CaptureControl provider skips raw poll_encoded_frame calls
        // under pacer backlog > 38ms, still emits periodic frames once >= 120ms elapsed, and
        // immediately honors forced IDR without waiting 120ms.
        struct CountingPipeline {
            polls: Arc<std::sync::atomic::AtomicUsize>,
            frame_id: u32,
            gop_id: u32,
        }
        impl CapturePipelineOps for CountingPipeline {
            fn active_dimensions(&self) -> (u16, u16) {
                (1920, 1080)
            }
            fn active_codec(&self) -> VideoCodec {
                VideoCodec::Hevc
            }
            fn active_color_profile(&self) -> CaptureColorProfile {
                CaptureColorProfile::Sdr8Bit420Bt709
            }
            fn is_ten_bit(&self) -> bool {
                false
            }
            fn is_hardware_encoder(&self) -> bool {
                true
            }
            fn is_gpu_zero_copy(&self) -> bool {
                true
            }
            fn set_hide_cursor(&mut self, _hide: bool) {}
            fn set_bitrate_kbps(&mut self, _kbps: u32) {}
            fn poll_encoded_frame(
                &mut self,
                force_keyframe: bool,
            ) -> Result<Option<EncodedVideoFrame>> {
                self.polls.fetch_add(1, Ordering::SeqCst);
                self.frame_id += 1;
                if force_keyframe || self.gop_id == 0 {
                    self.gop_id += 1;
                }
                let mut hdr = VideoFrameHeader {
                    gop_id: self.gop_id,
                    frame_id: self.frame_id,
                    pts_us: u64::from(self.frame_id) * 16_666,
                    width: 1920,
                    height: 1080,
                    codec: VideoCodec::Hevc,
                    flags: if force_keyframe || self.frame_id == 1 {
                        vela_protocol::VIDEO_FLAG_KEYFRAME
                    } else {
                        0
                    },
                };
                if force_keyframe {
                    hdr.flags |= vela_protocol::VIDEO_FLAG_KEYFRAME;
                }
                Ok(Some(EncodedVideoFrame {
                    header: hdr,
                    payload: Bytes::from_static(&[0x00, 0x00, 0x00, 0x01, 0x26]),
                    encode_us: 1_000,
                    acquired_at: None,
                }))
            }
            fn poll_queued_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
                Ok(None)
            }
            fn capture_still_raw_into(
                &mut self,
                _out_buf: &mut Vec<u8>,
            ) -> Result<Option<(u32, u32, usize, u32)>> {
                Ok(None)
            }
        }

        let delay_atomic = Arc::new(AtomicU64::new(0));
        let control = CaptureControl::new(60, 4_000, false);
        {
            let d = Arc::clone(&delay_atomic);
            control.set_pacer_queue_delay_provider(Arc::new(move || d.load(Ordering::Relaxed)));
        }
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (v_tx, mut v_rx) = tokio::sync::mpsc::channel::<EncodedVideoFrame>(32);
        let ctrl_loop = Arc::clone(&control);
        let polls_loop = Arc::clone(&polls);
        let handle = std::thread::spawn(move || {
            run_capture_loop_with_factory(
                CaptureConfig {
                    fps: 60,
                    ..CaptureConfig::default()
                },
                CaptureExtras {
                    is_wan: Some(true),
                    ..CaptureExtras::default()
                },
                ctrl_loop,
                v_tx,
                None,
                std::time::Duration::from_secs(60),
                std::time::Duration::from_millis(10),
                move |_cfg, _ext| {
                    Ok(CountingPipeline {
                        polls: Arc::clone(&polls_loop),
                        frame_id: 0,
                        gop_id: 0,
                    })
                },
            );
        });

        // Wait for initial IDR frame, then engage heavy pacer backlog (80ms > 38ms).
        let first = v_rx.blocking_recv().expect("initial frame");
        assert!(first.header.is_keyframe());
        delay_atomic.store(80, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(75));
        // Drain any frames emitted in that ~75ms window; raw polls must be severely throttled
        // (far below the 4-5 frames 60fps would normally encode in 75ms).
        let mut drained_under_backlog = 0usize;
        while v_rx.try_recv().is_ok() {
            drained_under_backlog += 1;
        }
        assert!(
            drained_under_backlog <= 2,
            "pacer backlog > 38ms must throttle raw capture ingress (got {drained_under_backlog} frames in 75ms)"
        );

        // Request forced IDR while pacer backlog is STILL 80ms -> must emit keyframe promptly (< 60ms).
        control.request_keyframe();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(80);
        let mut saw_forced_idr = false;
        while std::time::Instant::now() < deadline {
            if let Ok(frame) = v_rx.try_recv()
                && frame.header.is_keyframe()
            {
                saw_forced_idr = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
        assert!(
            saw_forced_idr,
            "forced IDR must never be blocked by pacer ingress backpressure"
        );

        control.stop();
        let _ = handle.join();
    }

    #[test]
    fn dynamic_bitrate_update_triggers_at_8pct_or_250kbps() {
        assert!(!should_apply_dynamic_bitrate_update(2_000, 2_000));
        // Small noise (<200 kbps and <8%) is ignored.
        assert!(!should_apply_dynamic_bitrate_update(2_000, 2_100));
        // 2000 -> 2200 (+200 kbps, +10% >= 8%): applied immediately for low-bitrate WAN recovery.
        assert!(should_apply_dynamic_bitrate_update(2_000, 2_200));
        // 2100 -> 2400 (+300 kbps, +14.3%): applied immediately.
        assert!(should_apply_dynamic_bitrate_update(2_100, 2_400));
        // Higher bitrates: tiny 0.5%–3.5% jitter/step noise MUST NOT spam NVENC VBV reconfig.
        assert!(!should_apply_dynamic_bitrate_update(10_000, 10_250));
        assert!(should_apply_dynamic_bitrate_update(10_000, 10_800));
        assert!(!should_apply_dynamic_bitrate_update(35_000, 36_250));
        assert!(!should_apply_dynamic_bitrate_update(50_000, 49_044));
        assert!(should_apply_dynamic_bitrate_update(35_000, 38_000));
        assert!(should_apply_dynamic_bitrate_update(50_000, 42_500));
        // Reaching the 50 Mbps ceiling from 47.5 Mbps still converges cleanly.
        assert!(should_apply_dynamic_bitrate_update(47_500, 50_000));
        assert!(!should_apply_dynamic_bitrate_update(49_872, 50_000));
        // Unified 800 kbps floor convergence & upward >= 500ms rate-limit vs immediate downward cut.
        assert!(should_apply_dynamic_bitrate_update(1_050, 800));
        assert!(should_apply_dynamic_bitrate_update_timed(
            6_000,
            4_500,
            std::time::Duration::from_millis(50)
        ));
        assert!(!should_apply_dynamic_bitrate_update_timed(
            4_500,
            5_500,
            std::time::Duration::from_millis(250)
        ));
        assert!(should_apply_dynamic_bitrate_update_timed(
            4_500,
            5_500,
            std::time::Duration::from_millis(500)
        ));
    }

    #[test]
    fn still_overlay_capability_gate_enables_only_desktop_sdr_unpaused_interactive() {
        // Desktop viewers + SDR + unpaused + interactive -> ON
        for ff in [
            "desktop",
            "desktop-macos",
            "desktop-windows",
            "desktop-linux",
            "mac",
            "macos",
            "windows",
            "linux",
            " Desktop ",
        ] {
            assert!(
                should_enable_still_overlay(ff, false, false, true),
                "expected still overlay ON for desktop form_factor={ff:?}"
            );
        }
        // Mobile, agent, unknown, HDR, paused, or non-interactive -> strictly OFF
        for ff in ["phone", "tablet", "agent", "", "android"] {
            assert!(
                !should_enable_still_overlay(ff, false, false, true),
                "expected still overlay OFF for non-desktop form_factor={ff:?}"
            );
        }
        assert!(!should_enable_still_overlay("desktop", true, false, true)); // HDR PQ -> OFF
        assert!(!should_enable_still_overlay("desktop", false, true, true)); // paused -> OFF
        assert!(!should_enable_still_overlay("desktop", false, false, false)); // lock/secure -> OFF
    }

    #[test]
    fn still_overlay_suppressed_on_wan_or_low_bitrate_and_kept_on_lan_desktop() {
        let threshold = still_worker::STILL_WAN_BITRATE_THRESHOLD_KBPS;
        // LAN >= 15 Mbps desktop SDR -> ON
        assert!(should_allow_idle_still_overlay(
            true, false, false, threshold
        ));
        assert!(should_allow_idle_still_overlay(true, false, false, 35_000));
        // WAN (even at high bitrate) -> strictly OFF
        assert!(!should_allow_idle_still_overlay(true, false, true, 45_000));
        assert!(!should_allow_idle_still_overlay(
            true, false, true, threshold
        ));
        // LAN degraded below 15 Mbps -> strictly OFF
        assert!(!should_allow_idle_still_overlay(
            true,
            false,
            false,
            threshold - 1
        ));
        assert!(!should_allow_idle_still_overlay(true, false, false, 8_000));
        // Disabled or HDR PQ -> strictly OFF
        assert!(!should_allow_idle_still_overlay(
            false, false, false, 35_000
        ));
        assert!(!should_allow_idle_still_overlay(true, true, false, 35_000));
    }

    #[test]
    fn capture_loop_suppresses_idle_still_overlay_on_wan_and_low_bitrate() {
        use std::sync::atomic::AtomicUsize;

        struct IdleStillProbePipeline {
            poll_count: usize,
            begin_calls: Arc<AtomicUsize>,
        }

        impl CapturePipelineOps for IdleStillProbePipeline {
            fn active_dimensions(&self) -> (u16, u16) {
                (16, 8)
            }
            fn active_codec(&self) -> VideoCodec {
                VideoCodec::Hevc
            }
            fn active_color_profile(&self) -> CaptureColorProfile {
                CaptureColorProfile::Sdr8Bit420Bt709
            }
            fn is_ten_bit(&self) -> bool {
                false
            }
            fn is_hardware_encoder(&self) -> bool {
                true
            }
            fn is_gpu_zero_copy(&self) -> bool {
                true
            }
            fn set_hide_cursor(&mut self, _hide: bool) {}
            fn set_bitrate_kbps(&mut self, _kbps: u32) {}
            fn poll_encoded_frame(
                &mut self,
                _force_keyframe: bool,
            ) -> Result<Option<EncodedVideoFrame>> {
                self.poll_count += 1;
                if self.poll_count == 1 {
                    return Ok(Some(EncodedVideoFrame {
                        header: vela_protocol::VideoFrameHeader {
                            gop_id: 1,
                            frame_id: 1,
                            width: 16,
                            height: 8,
                            codec: VideoCodec::Hevc,
                            flags: 0x01,
                            pts_us: 16_000,
                        },
                        payload: Bytes::from_static(&[0x00, 0x00, 0x00, 0x01, 0x26]),
                        encode_us: 100,
                        acquired_at: None,
                    }));
                }
                Ok(None)
            }
            fn poll_queued_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
                Ok(None)
            }
            fn capture_still_raw_into(
                &mut self,
                _out_buf: &mut Vec<u8>,
            ) -> Result<Option<(u32, u32, usize, u32)>> {
                Ok(None)
            }
            fn begin_still_readback(&mut self) -> Result<bool> {
                self.begin_calls.fetch_add(1, Ordering::Relaxed);
                Ok(true)
            }
            fn poll_still_readback_into(
                &mut self,
                out_buf: &mut Vec<u8>,
            ) -> Result<StillReadbackPoll> {
                out_buf.resize(16 * 8 * 4, 0xCC);
                Ok(StillReadbackPoll::Ready(
                    16,
                    8,
                    16 * 4,
                    still_worker::STILL_MAX_LONG_EDGE,
                ))
            }
            fn cancel_still_readback(&mut self) {}
        }

        for (is_wan, bitrate_kbps, label) in [
            (true, 45_000, "wan_high_bitrate"),
            (
                false,
                still_worker::STILL_WAN_BITRATE_THRESHOLD_KBPS - 1,
                "lan_sub_15mbps",
            ),
        ] {
            let control = CaptureControl::new(60, bitrate_kbps, false);
            control.set_is_wan(is_wan);
            control.set_still_overlay_enabled(true);
            let (v_tx, _v_rx) = tokio::sync::mpsc::channel(8);
            let (s_tx, mut s_rx) = tokio::sync::mpsc::channel(4);
            let begins = Arc::new(AtomicUsize::new(0));
            let b_c = Arc::clone(&begins);
            let ctrl = Arc::clone(&control);
            let h = std::thread::spawn(move || {
                run_capture_loop_with_factory(
                    CaptureConfig {
                        width: 16,
                        height: 8,
                        fps: 60,
                        bitrate_kbps,
                        codec: VideoCodec::Hevc,
                        prefer_virtual_display: false,
                        hide_cursor: false,
                    },
                    CaptureExtras::default(),
                    ctrl,
                    v_tx,
                    Some(s_tx),
                    std::time::Duration::from_millis(10),
                    std::time::Duration::from_millis(10),
                    move |_, _| {
                        Ok(IdleStillProbePipeline {
                            poll_count: 0,
                            begin_calls: Arc::clone(&b_c),
                        })
                    },
                );
            });
            std::thread::sleep(std::time::Duration::from_millis(60));
            control.stop();
            let _ = h.join();

            assert_eq!(
                begins.load(Ordering::Relaxed),
                0,
                "{label}: capture loop must never trigger still readback"
            );
            assert!(
                s_rx.try_recv().is_err(),
                "{label}: capture loop must never emit idle still frame"
            );
        }
    }

    #[test]
    fn two_phase_still_readback_handles_pending_and_cancels_on_motion_resume() {
        use std::sync::atomic::AtomicUsize;

        struct TwoPhaseStillPipeline {
            /// 0 = emit initial motion frame, 1..=pending_polls = idle,
            /// then either emit motion resume (if `interrupt_with_motion`) or keep idle.
            poll_count: usize,
            pending_polls_before_ready: usize,
            interrupt_with_motion: bool,
            color_profile: CaptureColorProfile,
            begin_calls: Arc<AtomicUsize>,
            poll_calls: Arc<AtomicUsize>,
            cancel_calls: Arc<AtomicUsize>,
            in_flight: bool,
            in_flight_polls: usize,
        }

        impl CapturePipelineOps for TwoPhaseStillPipeline {
            fn active_dimensions(&self) -> (u16, u16) {
                (16, 8)
            }
            fn active_codec(&self) -> VideoCodec {
                VideoCodec::Hevc
            }
            fn active_color_profile(&self) -> CaptureColorProfile {
                self.color_profile
            }
            fn is_ten_bit(&self) -> bool {
                self.color_profile.is_ten_bit()
            }
            fn is_hardware_encoder(&self) -> bool {
                true
            }
            fn is_gpu_zero_copy(&self) -> bool {
                true
            }
            fn set_hide_cursor(&mut self, _hide: bool) {}
            fn set_bitrate_kbps(&mut self, _kbps: u32) {}
            fn poll_encoded_frame(
                &mut self,
                _force_keyframe: bool,
            ) -> Result<Option<EncodedVideoFrame>> {
                self.poll_count += 1;
                let emit_motion = self.poll_count == 1
                    || (self.interrupt_with_motion && self.in_flight && self.in_flight_polls >= 1);
                if emit_motion {
                    return Ok(Some(EncodedVideoFrame {
                        header: vela_protocol::VideoFrameHeader {
                            gop_id: 1,
                            frame_id: self.poll_count as u32,
                            width: 16,
                            height: 8,
                            codec: VideoCodec::Hevc,
                            flags: if self.poll_count == 1 { 0x01 } else { 0x00 },
                            pts_us: (self.poll_count as u64) * 16_000,
                        },
                        payload: Bytes::from_static(&[0x00, 0x00, 0x00, 0x01, 0x26]),
                        encode_us: 100,
                        acquired_at: None,
                    }));
                }
                Ok(None)
            }
            fn poll_queued_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
                Ok(None)
            }
            fn capture_still_raw_into(
                &mut self,
                _out_buf: &mut Vec<u8>,
            ) -> Result<Option<(u32, u32, usize, u32)>> {
                Ok(None)
            }
            fn begin_still_readback(&mut self) -> Result<bool> {
                self.begin_calls.fetch_add(1, Ordering::Relaxed);
                self.in_flight = true;
                self.in_flight_polls = 0;
                Ok(true)
            }
            fn poll_still_readback_into(
                &mut self,
                out_buf: &mut Vec<u8>,
            ) -> Result<StillReadbackPoll> {
                self.poll_calls.fetch_add(1, Ordering::Relaxed);
                if !self.in_flight {
                    return Ok(StillReadbackPoll::NotAvailable);
                }
                self.in_flight_polls += 1;
                if self.in_flight_polls <= self.pending_polls_before_ready {
                    return Ok(StillReadbackPoll::Pending);
                }
                self.in_flight = false;
                out_buf.resize(16 * 8 * 4, 0xCC);
                Ok(StillReadbackPoll::Ready(
                    16,
                    8,
                    16 * 4,
                    still_worker::STILL_MAX_LONG_EDGE,
                ))
            }
            fn cancel_still_readback(&mut self) {
                self.cancel_calls.fetch_add(1, Ordering::Relaxed);
                self.in_flight = false;
            }
        }

        // Case 1: Desktop SDR -> Phase 1 begins, Phase 2 gets Pending (0ms stall) then Ready -> emits PNG.
        {
            let control = CaptureControl::new(60, 25_000, false);
            control.set_still_overlay_enabled(true);
            let (v_tx, _v_rx) = tokio::sync::mpsc::channel(8);
            let (s_tx, mut s_rx) = tokio::sync::mpsc::channel(4);
            let begins = Arc::new(AtomicUsize::new(0));
            let polls = Arc::new(AtomicUsize::new(0));
            let cancels = Arc::new(AtomicUsize::new(0));
            let (b_c, p_c, c_c) = (
                Arc::clone(&begins),
                Arc::clone(&polls),
                Arc::clone(&cancels),
            );
            let ctrl = Arc::clone(&control);
            let h = std::thread::spawn(move || {
                run_capture_loop_with_factory(
                    CaptureConfig {
                        width: 16,
                        height: 8,
                        fps: 60,
                        bitrate_kbps: 25_000,
                        codec: VideoCodec::Hevc,
                        prefer_virtual_display: false,
                        hide_cursor: false,
                    },
                    CaptureExtras::default(),
                    ctrl,
                    v_tx,
                    Some(s_tx),
                    std::time::Duration::from_millis(10),
                    std::time::Duration::from_millis(10),
                    move |_, _| {
                        Ok(TwoPhaseStillPipeline {
                            poll_count: 0,
                            pending_polls_before_ready: 2,
                            interrupt_with_motion: false,
                            color_profile: CaptureColorProfile::Sdr8Bit420Bt709,
                            begin_calls: Arc::clone(&b_c),
                            poll_calls: Arc::clone(&p_c),
                            cancel_calls: Arc::clone(&c_c),
                            in_flight: false,
                            in_flight_polls: 0,
                        })
                    },
                );
            });

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            let still = loop {
                if let Ok(s) = s_rx.try_recv() {
                    break s;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for 2-phase still"
                );
                std::thread::sleep(std::time::Duration::from_millis(4));
            };
            control.stop();
            let _ = h.join();

            assert_eq!(still.header.format, vela_protocol::StillFormat::Png);
            assert_eq!((still.header.width, still.header.height), (16, 8));
            assert_eq!(begins.load(Ordering::Relaxed), 1);
            assert!(polls.load(Ordering::Relaxed) >= 3);
            assert_eq!(cancels.load(Ordering::Relaxed), 0);
        }

        // Case 2: Live motion arrives while Phase 1 readback is Pending -> MUST cancel immediately!
        {
            let control = CaptureControl::new(60, 25_000, false);
            control.set_still_overlay_enabled(true);
            let (v_tx, _v_rx) = tokio::sync::mpsc::channel(32);
            let (s_tx, mut s_rx) = tokio::sync::mpsc::channel(4);
            let begins = Arc::new(AtomicUsize::new(0));
            let polls = Arc::new(AtomicUsize::new(0));
            let cancels = Arc::new(AtomicUsize::new(0));
            let (b_c, p_c, c_c) = (
                Arc::clone(&begins),
                Arc::clone(&polls),
                Arc::clone(&cancels),
            );
            let ctrl = Arc::clone(&control);
            let h = std::thread::spawn(move || {
                run_capture_loop_with_factory(
                    CaptureConfig {
                        width: 16,
                        height: 8,
                        fps: 60,
                        bitrate_kbps: 25_000,
                        codec: VideoCodec::Hevc,
                        prefer_virtual_display: false,
                        hide_cursor: false,
                    },
                    CaptureExtras::default(),
                    ctrl,
                    v_tx,
                    Some(s_tx),
                    std::time::Duration::from_millis(10),
                    std::time::Duration::from_millis(10),
                    move |_, _| {
                        Ok(TwoPhaseStillPipeline {
                            poll_count: 0,
                            pending_polls_before_ready: 10,
                            interrupt_with_motion: true,
                            color_profile: CaptureColorProfile::Sdr8Bit420Bt709,
                            begin_calls: Arc::clone(&b_c),
                            poll_calls: Arc::clone(&p_c),
                            cancel_calls: Arc::clone(&c_c),
                            in_flight: false,
                            in_flight_polls: 0,
                        })
                    },
                );
            });

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while cancels.load(Ordering::Relaxed) == 0 && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            control.stop();
            let _ = h.join();

            assert!(
                cancels.load(Ordering::Relaxed) >= 1,
                "pending still readback must be cancelled immediately when live motion resumes"
            );
            assert!(
                s_rx.try_recv().is_err(),
                "cancelled pending readback must not emit a stale still frame"
            );
        }

        // Case 3: HDR PQ pipeline -> defense-in-depth keeps still readback strictly OFF even if flag set.
        {
            let control = CaptureControl::new(60, 25_000, false);
            control.set_still_overlay_enabled(true);
            let (v_tx, _v_rx) = tokio::sync::mpsc::channel(8);
            let (s_tx, mut s_rx) = tokio::sync::mpsc::channel(4);
            let begins = Arc::new(AtomicUsize::new(0));
            let polls = Arc::new(AtomicUsize::new(0));
            let cancels = Arc::new(AtomicUsize::new(0));
            let (b_c, p_c, c_c) = (
                Arc::clone(&begins),
                Arc::clone(&polls),
                Arc::clone(&cancels),
            );
            let ctrl = Arc::clone(&control);
            let h = std::thread::spawn(move || {
                run_capture_loop_with_factory(
                    CaptureConfig {
                        width: 16,
                        height: 8,
                        fps: 60,
                        bitrate_kbps: 25_000,
                        codec: VideoCodec::Hevc,
                        prefer_virtual_display: false,
                        hide_cursor: false,
                    },
                    CaptureExtras::default(),
                    ctrl,
                    v_tx,
                    Some(s_tx),
                    std::time::Duration::from_millis(10),
                    std::time::Duration::from_millis(10),
                    move |_, _| {
                        Ok(TwoPhaseStillPipeline {
                            poll_count: 0,
                            pending_polls_before_ready: 0,
                            interrupt_with_motion: false,
                            color_profile: CaptureColorProfile::Hdr10Bit420PqBt2020,
                            begin_calls: Arc::clone(&b_c),
                            poll_calls: Arc::clone(&p_c),
                            cancel_calls: Arc::clone(&c_c),
                            in_flight: false,
                            in_flight_polls: 0,
                        })
                    },
                );
            });

            std::thread::sleep(std::time::Duration::from_millis(50));
            control.stop();
            let _ = h.join();

            assert_eq!(begins.load(Ordering::Relaxed), 0);
            assert!(s_rx.try_recv().is_err());
        }

        // Case 4: Wedged driver returning Pending indefinitely -> MUST cancel after bounded cap
        // and NOT re-trigger endlessly on the same static frame.
        {
            let control = CaptureControl::new(60, 25_000, false);
            control.set_still_overlay_enabled(true);
            let (v_tx, _v_rx) = tokio::sync::mpsc::channel(8);
            let (s_tx, mut s_rx) = tokio::sync::mpsc::channel(4);
            let begins = Arc::new(AtomicUsize::new(0));
            let polls = Arc::new(AtomicUsize::new(0));
            let cancels = Arc::new(AtomicUsize::new(0));
            let (b_c, p_c, c_c) = (
                Arc::clone(&begins),
                Arc::clone(&polls),
                Arc::clone(&cancels),
            );
            let ctrl = Arc::clone(&control);
            let h = std::thread::spawn(move || {
                run_capture_loop_with_factory(
                    CaptureConfig {
                        width: 16,
                        height: 8,
                        fps: 60,
                        bitrate_kbps: 25_000,
                        codec: VideoCodec::Hevc,
                        prefer_virtual_display: false,
                        hide_cursor: false,
                    },
                    CaptureExtras::default(),
                    ctrl,
                    v_tx,
                    Some(s_tx),
                    std::time::Duration::from_millis(10),
                    std::time::Duration::from_millis(10),
                    move |_, _| {
                        Ok(TwoPhaseStillPipeline {
                            poll_count: 0,
                            pending_polls_before_ready: usize::MAX,
                            interrupt_with_motion: false,
                            color_profile: CaptureColorProfile::Sdr8Bit420Bt709,
                            begin_calls: Arc::clone(&b_c),
                            poll_calls: Arc::clone(&p_c),
                            cancel_calls: Arc::clone(&c_c),
                            in_flight: false,
                            in_flight_polls: 0,
                        })
                    },
                );
            });

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while cancels.load(Ordering::Relaxed) == 0 && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            // Wait a few extra ticks to confirm it stays quiescent instead of re-beginning.
            std::thread::sleep(std::time::Duration::from_millis(30));
            control.stop();
            let _ = h.join();

            assert_eq!(
                begins.load(Ordering::Relaxed),
                1,
                "cancelled wedged readback must not endlessly re-begin on the same static frame"
            );
            assert_eq!(
                cancels.load(Ordering::Relaxed),
                1,
                "wedged Pending readback must be cancelled once after bounded retry budget"
            );
            assert!(polls.load(Ordering::Relaxed) <= (STILL_READBACK_MAX_PENDING_POLLS as usize));
            assert!(s_rx.try_recv().is_err());
        }
    }

    #[test]
    fn four_k_bitrate_downscale_guard_scales_with_hysteresis_and_restores_native_4k() {
        let t0 = std::time::Instant::now();

        // Non-4K display (< 3000px) never triggers 4K downscaling.
        let mut fhd = FourKBitrateDownscaleGuard::new(2560, 1440);
        assert!(!fhd.is_4k_display());
        assert_eq!(fhd.on_sample(t0, true, 10_000, 60), None);
        assert_eq!(
            fhd.on_sample(t0 + std::time::Duration::from_secs(10), true, 10_000, 60),
            None
        );

        // 4K physical display at 30fps and 15 Mbps: 1440p has ~0.135 bpp (>= 0.10) -> scales to 2560x1440.
        let mut guard_30 = FourKBitrateDownscaleGuard::new(3840, 2160);
        assert!(guard_30.is_4k_display());
        // Virtual display never triggers physical 4K guard.
        assert_eq!(guard_30.on_sample(t0, false, 15_000, 30), None);
        // Transient dip (< 6s hold) does not trigger.
        assert_eq!(guard_30.on_sample(t0, true, 15_000, 30), None);
        assert_eq!(
            guard_30.on_sample(t0 + std::time::Duration::from_secs(5), true, 15_000, 30),
            None
        );
        // Sustained 6s < 18 Mbps triggers proportional 1440p downscale.
        assert_eq!(
            guard_30.on_sample(t0 + std::time::Duration::from_secs(6), true, 15_000, 30),
            Some((2560, 1440, true))
        );
        assert!(guard_30.is_downscaled());

        // Hysteresis band (18..24 Mbps): stays at 1440p without flapping.
        let t_after_cd = t0 + std::time::Duration::from_secs(60);
        assert_eq!(guard_30.on_sample(t_after_cd, true, 21_000, 30), None);
        assert_eq!(
            guard_30.on_sample(
                t_after_cd + std::time::Duration::from_secs(10),
                true,
                23_999,
                30
            ),
            None
        );
        assert!(guard_30.is_downscaled());

        // Sustained >= 24 Mbps for 8s restores native 4K.
        let t_rec = t_after_cd + std::time::Duration::from_secs(20);
        assert_eq!(guard_30.on_sample(t_rec, true, 24_000, 30), None);
        assert_eq!(
            guard_30.on_sample(t_rec + std::time::Duration::from_secs(7), true, 25_000, 30),
            None
        );
        assert_eq!(
            guard_30.on_sample(t_rec + std::time::Duration::from_secs(8), true, 25_000, 30),
            Some((3840, 2160, false))
        );
        assert!(!guard_30.is_downscaled());

        // 4K physical display at 60fps and 15 Mbps: 1440p is 0.068 bpp (< 0.10), so selects 1080p (~0.121 bpp).
        let mut guard_60 = FourKBitrateDownscaleGuard::new(3840, 2160);
        assert_eq!(guard_60.on_sample(t0, true, 15_000, 60), None);
        assert_eq!(
            guard_60.on_sample(t0 + std::time::Duration::from_secs(6), true, 15_000, 60),
            Some((1920, 1080, true))
        );
    }

    #[test]
    fn coordinated_resolution_step_shares_cooldown_and_blocks_sub_24mbps_4k_upscale() {
        let t0 = std::time::Instant::now();
        let mut ladder = EncodeResolutionLadder::new(3840, 2160);
        let mut four_k = FourKBitrateDownscaleGuard::new(1920, 1080);

        // 1. Ladder steps down 4K -> 1920x1080 after 15s congestion.
        assert_eq!(
            coordinate_resolution_step(
                &mut ladder,
                &mut four_k,
                t0,
                true,
                true,
                true,
                false,
                10_000,
                60,
            ),
            None
        );
        let t1 = t0 + RESOLUTION_DOWNSCALE_HOLD;
        assert_eq!(
            coordinate_resolution_step(
                &mut ladder,
                &mut four_k,
                t1,
                true,
                true,
                true,
                false,
                10_000,
                60,
            ),
            Some((1920, 1080, "congestion_resolution"))
        );
        // four_k must now be synced to 1920 ceiling & 45s cooldown.
        assert!(four_k.is_downscaled());

        // 2. Congestion clears at 10 Mbps (>= 6 Mbps ladder threshold, but < 24 Mbps 4K restore threshold):
        //    even after cooldown + upscale hold, ladder MUST NOT upscale back to 4K!
        let t2 = t1 + RESOLUTION_RESTART_COOLDOWN + std::time::Duration::from_secs(1);
        assert_eq!(
            coordinate_resolution_step(
                &mut ladder,
                &mut four_k,
                t2,
                true,
                false,
                false,
                true,
                10_000,
                60,
            ),
            None
        );
        let t3 = t2 + RESOLUTION_UPSCALE_HOLD + std::time::Duration::from_secs(5);
        assert_eq!(
            coordinate_resolution_step(
                &mut ladder,
                &mut four_k,
                t3,
                true,
                false,
                false,
                true,
                10_000,
                60,
            ),
            None
        );
        assert_eq!(ladder.current_dimensions(), (1920, 1080));

        // 3. Once bitrate recovers >= 24 Mbps for 8s, ladder restores native 4K and clears four_k.
        let t4 = t3 + std::time::Duration::from_secs(1);
        assert_eq!(
            coordinate_resolution_step(
                &mut ladder,
                &mut four_k,
                t4,
                true,
                false,
                false,
                true,
                25_000,
                60,
            ),
            None
        );
        let t5 = t4 + RESOLUTION_UPSCALE_HOLD;
        assert_eq!(
            coordinate_resolution_step(
                &mut ladder,
                &mut four_k,
                t5,
                true,
                false,
                false,
                true,
                25_000,
                60,
            ),
            Some((3840, 2160, "recovery"))
        );
        assert!(!four_k.is_downscaled());

        // 4. Immediately after ladder restores 4K, shared cooldown & hold prevent four_k from
        //    triggering an immediate back-to-back MFT restart even if bitrate dips < 18 Mbps.
        let t6 = t5 + std::time::Duration::from_secs(1);
        assert_eq!(
            coordinate_resolution_step(
                &mut ladder,
                &mut four_k,
                t6,
                true,
                false,
                false,
                false,
                12_000,
                60,
            ),
            None
        );
        assert_eq!(
            coordinate_resolution_step(
                &mut ladder,
                &mut four_k,
                t5 + RESOLUTION_RESTART_COOLDOWN - std::time::Duration::from_millis(100),
                true,
                false,
                false,
                false,
                12_000,
                60,
            ),
            None
        );

        // 5. After both shared cooldown and FOUR_K_DOWNSCALE_HOLD elapse, four_k downscales to
        //    1080p and sets ladder's shared cooldown so ladder cannot restart immediately after.
        let t7 = (t5 + RESOLUTION_RESTART_COOLDOWN + std::time::Duration::from_secs(1))
            .max(t6 + FOUR_K_DOWNSCALE_HOLD);
        assert_eq!(
            coordinate_resolution_step(
                &mut ladder,
                &mut four_k,
                t7,
                true,
                false,
                false,
                false,
                12_000,
                60,
            ),
            Some((1920, 1080, "4k_bitrate_downscale"))
        );
        assert_eq!(
            coordinate_resolution_step(
                &mut ladder,
                &mut four_k,
                t7 + RESOLUTION_DOWNSCALE_HOLD,
                true,
                true,
                true,
                false,
                4_000,
                60,
            ),
            None,
            "shared cooldown must prevent ladder from restarting immediately after four_k step"
        );
    }

    #[test]
    fn four_k_guard_allows_1280_to_1600_to_1920_recovery_at_20mbps_while_blocking_4k() {
        let t0 = std::time::Instant::now();
        let mut ladder = EncodeResolutionLadder::new(3840, 2160);
        let mut four_k = FourKBitrateDownscaleGuard::new(3840, 2160);

        // Step ladder all the way down: 3840 -> 1920 -> 1600 -> 1280.
        let mut now = t0;
        for expected_long in [1920u16, 1600u16, 1280u16] {
            let _ = coordinate_resolution_step(
                &mut ladder,
                &mut four_k,
                now,
                true,
                true,
                true,
                false,
                4_000,
                60,
            );
            now += RESOLUTION_DOWNSCALE_HOLD;
            let step = coordinate_resolution_step(
                &mut ladder,
                &mut four_k,
                now,
                true,
                true,
                true,
                false,
                4_000,
                60,
            );
            assert_eq!(step.map(|(w, h, _)| w.max(h)), Some(expected_long));
            now += RESOLUTION_RESTART_COOLDOWN + std::time::Duration::from_secs(1);
        }
        assert_eq!(ladder.current_long_edge(), 1280);

        // Congestion clears at 20 Mbps (< 24 Mbps 4K restore threshold):
        // Ladder MUST recover 1280 -> 1600 -> 1920 cleanly!
        for expected_long in [1600u16, 1920u16] {
            let _ = coordinate_resolution_step(
                &mut ladder,
                &mut four_k,
                now,
                true,
                false,
                false,
                true,
                20_000,
                60,
            );
            now += RESOLUTION_UPSCALE_HOLD;
            let step = coordinate_resolution_step(
                &mut ladder,
                &mut four_k,
                now,
                true,
                false,
                false,
                true,
                20_000,
                60,
            );
            assert_eq!(step.map(|(w, h, _)| w.max(h)), Some(expected_long));
            now += RESOLUTION_RESTART_COOLDOWN + std::time::Duration::from_secs(1);
        }
        assert_eq!(ladder.current_long_edge(), 1920);

        // Next upscale rung is 3840 (4K): MUST remain blocked at 20 Mbps (< 24 Mbps)!
        let _ = coordinate_resolution_step(
            &mut ladder,
            &mut four_k,
            now,
            true,
            false,
            false,
            true,
            20_000,
            60,
        );
        now += RESOLUTION_UPSCALE_HOLD + std::time::Duration::from_secs(5);
        assert_eq!(
            coordinate_resolution_step(
                &mut ladder,
                &mut four_k,
                now,
                true,
                false,
                false,
                true,
                20_000,
                60,
            ),
            None
        );
        assert_eq!(ladder.current_long_edge(), 1920);
    }

    #[test]
    fn coordinate_resolution_step_bpp_smooth_motion_single_jump_no_4_5m_thrash() {
        let mut ladder = EncodeResolutionLadder::new_smooth_motion(2240, 1400);
        let mut four_k = FourKBitrateDownscaleGuard::new(2240, 1400);
        let t0 = std::time::Instant::now();

        // Static desktop text must never downscale even at 1.5 Mbps.
        for sec in 0..=10 {
            assert_eq!(
                coordinate_resolution_step_bpp(
                    &mut ladder,
                    &mut four_k,
                    t0 + std::time::Duration::from_secs(sec),
                    false,
                    1_500,
                    true,
                    60,
                ),
                None
            );
        }
        assert_eq!(ladder.current_long_edge(), 2240);

        // Sustained 4.07 Mbps active motion (4.5 Mbps WAN - 128 kbps audio):
        // after 4s hold, jumps directly to 1600x1000 in ONE single MFT restart (no 1920 -> 1600
        // cascade), and NEVER thrashes across BBR Cruise/ProbeUp swings (3.8..4.6 Mbps).
        let mut restarts = 0u32;
        let t_active = t0 + std::time::Duration::from_secs(11);
        for sec in 0..=60 {
            let bw = match sec % 6 {
                0 => 4_600, // ProbeUp
                1 => 3_800, // brief Drain
                _ => 4_100, // Cruise
            };
            if let Some((w, h, reason)) = coordinate_resolution_step_bpp(
                &mut ladder,
                &mut four_k,
                t_active + std::time::Duration::from_secs(sec),
                false,
                bw,
                false,
                60,
            ) {
                restarts += 1;
                assert_eq!(reason, "bpp_drs_downscale");
                assert_eq!((w, h), (1600, 1000));
            }
        }
        assert_eq!(
            restarts, 1,
            "SmoothMotion BPP DRS must settle in 1 restart on 4.5 Mbps WAN without thrashing"
        );
        assert_eq!(ladder.current_long_edge(), 1600);

        // Sustained 12 Mbps clean recovery upscales back toward native after >= 15s hold.
        let t_rec = t_active + std::time::Duration::from_secs(62);
        let mut upscaled = false;
        for sec in 0..=20 {
            if let Some((_, _, reason)) = coordinate_resolution_step_bpp(
                &mut ladder,
                &mut four_k,
                t_rec + std::time::Duration::from_secs(sec),
                false,
                12_000,
                false,
                60,
            ) {
                assert_eq!(reason, "bpp_drs_recovery");
                upscaled = true;
                break;
            }
        }
        assert!(
            upscaled,
            "sustained 12 Mbps must recover resolution cleanly"
        );
    }

    #[test]
    fn exam_rc5_cancelled_capture_aborts_after_lifecycle_lock_zero_zombie_cascade() {
        // Reproduces v0.9.0-rc.5 field log (2026-12-30T09:21:11Z..09:22:09Z):
        // Thread 1 stalled inside MfEncoderSession::open while holding PIPELINE_LIFECYCLE_LOCK.
        // Client reconnected/restarted 3 times; each detached thread waited on the lock and then
        // sequentially created 3 zombie NVENC pipelines AFTER control.stop() was already set!
        let lock = Arc::new(std::sync::Mutex::new(()));
        let opened_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        // Simulate Thread 1 holding PIPELINE_LIFECYCLE_LOCK during slow encoder open.
        let holder_guard = lock.lock().unwrap();

        let mut handles = Vec::new();
        let mut controls = Vec::new();
        for _ in 0..3 {
            let ctrl = CaptureControl::new(60, 8_000, false);
            controls.push(Arc::clone(&ctrl));
            let lock_bg = Arc::clone(&lock);
            let opened_bg = Arc::clone(&opened_count);
            handles.push(std::thread::spawn(move || {
                run_with_lifecycle_lock_if_not_stopped(&lock_bg, Some(ctrl.stop_flag()), || {
                    opened_bg.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }));
        }

        // Wait briefly so zombie threads are genuinely parked on `lock`, then stop them all
        // before releasing Thread 1's lock!
        std::thread::sleep(std::time::Duration::from_millis(25));
        for ctrl in &controls {
            ctrl.stop();
        }
        drop(holder_guard);

        for h in handles {
            let res = h.join().expect("thread join");
            assert!(
                res.is_err(),
                "stopped thread must abort cleanly upon acquiring lifecycle lock"
            );
        }
        assert_eq!(
            opened_count.load(Ordering::SeqCst),
            0,
            "ZERO zombie capture pipelines may open once CaptureControl::stop() has been signaled"
        );
    }

    #[test]
    fn exam_rc7_delayed_async_mft_drain_anchors_to_submission_without_vsync_skip() {
        use std::time::{Duration, Instant};

        // Part 1: `resolve_frame_pacing_anchor` MUST preserve `Some(submitted_at)` even when
        // `submitted_at < tick_now` (a pipelined Async MFT frame submitted on tick N and drained
        // on tick N+1 `NoFrame`), instead of clamping forward to `tick_now`!
        let t0 = Instant::now();
        let tick_next = t0 + Duration::from_micros(4_200);
        let emit_done = t0 + Duration::from_micros(5_400);
        let anchored = resolve_frame_pacing_anchor(tick_next, emit_done, 5_400, Some(t0));
        assert_eq!(
            anchored, t0,
            "pipelined Async MFT drain MUST anchor pacing to true submission Instant, not tick_now"
        );
        // Legacy callers without `acquired_at` keep `(emit_done - encode_us).max(tick_now)` fallback.
        let legacy = resolve_frame_pacing_anchor(tick_next, emit_done, 5_400, None);
        assert_eq!(legacy, tick_next);

        // Part 2: Deterministic 60Hz VSync simulation where 25% of frames take 5.5ms in NVENC
        // (draining on a subsequent `NoFrame` tick after a bounded kernel wait, NOT a 4ms blind
        // sleep). Anchoring to submission time MUST capture all 60/60 VSync frames without
        // pushing `next_frame_deadline` past the next 16.67ms VSync!
        let budget_60 = Duration::from_micros(16_667);
        let vsync_us = 16_667u64;
        let present_us: Vec<u64> = (1..=60).map(|i| i * vsync_us).collect();

        let run_sim = |use_submission_anchor: bool| -> usize {
            let mut sim_now_us = 0u64;
            let mut next_deadline_us = 0u64;
            let mut last_captured_idx: Option<usize> = None;
            let mut captured = 0usize;
            let mut waited_since_emit = false;
            let mut in_flight: Option<(u64, u64)> = None; // (submitted_us, ready_us)
            let end_us = *present_us.last().unwrap() + 25_000;

            while sim_now_us < end_us {
                let tick_us = sim_now_us;
                let max_dl = tick_us + budget_60.as_micros() as u64;
                if next_deadline_us > max_dl {
                    next_deadline_us = max_dl;
                }

                if let Some((submitted_us, ready_us)) = in_flight {
                    // Tick after 4ms post-submit timeout: `skip_acquire_wait = true`, NoFrame ->
                    // bounded `poll_ready_output_wait(2ms)` wakes at `ready_us`!
                    if ready_us <= tick_us + 2_000 {
                        sim_now_us = ready_us.max(tick_us);
                        in_flight = None;
                        captured += 1;
                        let emit_done = t0 + Duration::from_micros(sim_now_us);
                        let hint = use_submission_anchor
                            .then_some(t0 + Duration::from_micros(submitted_us));
                        let frame_acquired = resolve_frame_pacing_anchor(
                            t0 + Duration::from_micros(tick_us),
                            emit_done,
                            sim_now_us.saturating_sub(submitted_us),
                            hint,
                        );
                        let waited = waited_since_emit;
                        waited_since_emit = false;
                        let nd = advance_deadline_after_frame_emit(
                            t0 + Duration::from_micros(next_deadline_us),
                            frame_acquired,
                            budget_60,
                            waited,
                        );
                        next_deadline_us = nd.saturating_duration_since(t0).as_micros() as u64;
                        sim_now_us = sim_now_us.max(next_deadline_us);
                    } else {
                        sim_now_us = tick_us + 2_000;
                        waited_since_emit = true;
                    }
                    continue;
                }

                let next_start = last_captured_idx.map_or(0, |i| i + 1);
                let wait_end_us = tick_us + 8_000;
                let acquired = if let Some(idx) = (next_start..present_us.len())
                    .rev()
                    .find(|&i| present_us[i] <= tick_us)
                {
                    Some((idx, tick_us, false))
                } else {
                    (next_start..present_us.len())
                        .find(|&i| present_us[i] <= wait_end_us)
                        .map(|idx| (idx, present_us[idx], (present_us[idx] - tick_us) > 1_000))
                };

                if let Some((idx, acquired_us, acquire_waited)) = acquired {
                    last_captured_idx = Some(idx);
                    // Every 4th frame hits a 5.5ms NVENC spike (exceeding 4ms post-submit wait).
                    let encode_us = if idx % 4 == 0 { 5_500 } else { 1_800 };
                    if encode_us > 4_000 {
                        // Post-submit 4ms wait expires -> `Ok((None, true))` (no blind 4ms sleep!).
                        in_flight = Some((acquired_us, acquired_us + encode_us));
                        sim_now_us = acquired_us + 4_000;
                        waited_since_emit = true;
                    } else {
                        captured += 1;
                        let emit_done_us = acquired_us + encode_us;
                        let waited = waited_since_emit || acquire_waited;
                        waited_since_emit = false;
                        let frame_acquired = resolve_frame_pacing_anchor(
                            t0 + Duration::from_micros(tick_us),
                            t0 + Duration::from_micros(emit_done_us),
                            encode_us,
                            Some(t0 + Duration::from_micros(acquired_us)),
                        );
                        let nd = advance_deadline_after_frame_emit(
                            t0 + Duration::from_micros(next_deadline_us),
                            frame_acquired,
                            budget_60,
                            waited,
                        );
                        next_deadline_us = nd.saturating_duration_since(t0).as_micros() as u64;
                        sim_now_us = emit_done_us.max(next_deadline_us);
                    }
                } else {
                    sim_now_us = wait_end_us;
                    waited_since_emit = true;
                }
            }
            captured
        };

        let captured_anchored = run_sim(true);
        assert_eq!(
            captured_anchored, 60,
            "submission-anchored delayed Async MFT drain must hold exact 60/60 VSync cadence, got {captured_anchored}/60"
        );
    }

    #[tokio::test]
    async fn exam_rc7_ingress_skip_drains_ready_mft_and_drops_do_not_refresh_last_encoded_at() {
        use std::sync::atomic::AtomicUsize;
        use std::time::{Duration, Instant};

        // Part 1: While `pacer_delay_ms > 38ms` skips raw capture ingress, ready/queued MFT
        // outputs MUST still drain cleanly AND any pending still readback MUST be cancelled.
        struct IngressDrainMockPipeline {
            raw_polls: Arc<AtomicUsize>,
            queued_ready: Arc<std::sync::Mutex<std::collections::VecDeque<EncodedVideoFrame>>>,
            still_started: Arc<AtomicBool>,
            cancel_still_calls: Arc<AtomicUsize>,
            started_still: bool,
            frame_id: u32,
        }

        impl CapturePipelineOps for IngressDrainMockPipeline {
            fn active_dimensions(&self) -> (u16, u16) {
                (1920, 1080)
            }
            fn active_codec(&self) -> VideoCodec {
                VideoCodec::Hevc
            }
            fn active_color_profile(&self) -> CaptureColorProfile {
                CaptureColorProfile::Sdr8Bit420Bt709
            }
            fn is_ten_bit(&self) -> bool {
                false
            }
            fn is_hardware_encoder(&self) -> bool {
                true
            }
            fn is_gpu_zero_copy(&self) -> bool {
                true
            }
            fn set_hide_cursor(&mut self, _hide: bool) {}
            fn set_bitrate_kbps(&mut self, _kbps: u32) {}
            fn poll_encoded_frame(
                &mut self,
                _force_keyframe: bool,
            ) -> Result<Option<EncodedVideoFrame>> {
                let n = self.raw_polls.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 1 {
                    self.frame_id += 1;
                    return Ok(Some(EncodedVideoFrame {
                        header: VideoFrameHeader {
                            gop_id: 1,
                            frame_id: self.frame_id,
                            pts_us: 16_667,
                            width: 1920,
                            height: 1080,
                            codec: VideoCodec::Hevc,
                            flags: vela_protocol::VIDEO_FLAG_KEYFRAME,
                        },
                        payload: Bytes::from_static(&[0x00, 0x00, 0x00, 0x01, 0x26]),
                        encode_us: 800,
                        acquired_at: Some(Instant::now()),
                    }));
                }
                Ok(None)
            }
            fn poll_queued_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
                Ok(self.queued_ready.lock().unwrap().pop_front())
            }
            fn capture_still_raw_into(
                &mut self,
                _out_buf: &mut Vec<u8>,
            ) -> Result<Option<(u32, u32, usize, u32)>> {
                Ok(None)
            }
            fn begin_still_readback(&mut self) -> Result<bool> {
                self.started_still = true;
                self.still_started.store(true, Ordering::SeqCst);
                Ok(true)
            }
            fn poll_still_readback_into(
                &mut self,
                _out_buf: &mut Vec<u8>,
            ) -> Result<StillReadbackPoll> {
                Ok(StillReadbackPoll::Pending)
            }
            fn cancel_still_readback(&mut self) {
                if self.started_still {
                    self.started_still = false;
                    self.cancel_still_calls.fetch_add(1, Ordering::SeqCst);
                }
            }
        }

        let pacer_delay = Arc::new(AtomicU64::new(0));
        let control = CaptureControl::new(60, 35_000, false);
        control.set_still_overlay_enabled(true);
        {
            let d = Arc::clone(&pacer_delay);
            control.set_pacer_queue_delay_provider(Arc::new(move || d.load(Ordering::Relaxed)));
        }
        let raw_polls = Arc::new(AtomicUsize::new(0));
        let queued_ready = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
        let still_started = Arc::new(AtomicBool::new(false));
        let cancel_still_calls = Arc::new(AtomicUsize::new(0));
        let (v_tx, mut v_rx) = tokio::sync::mpsc::channel::<EncodedVideoFrame>(8);
        let (s_tx, _s_rx) = tokio::sync::mpsc::channel::<EncodedStillFrame>(2);

        let ctrl_bg = Arc::clone(&control);
        let polls_bg = Arc::clone(&raw_polls);
        let queued_bg = Arc::clone(&queued_ready);
        let still_started_bg = Arc::clone(&still_started);
        let cancel_bg = Arc::clone(&cancel_still_calls);
        let handle = std::thread::spawn(move || {
            run_capture_loop_with_factory(
                CaptureConfig {
                    fps: 60,
                    ..CaptureConfig::default()
                },
                CaptureExtras::default(),
                ctrl_bg,
                v_tx,
                Some(s_tx),
                Duration::from_millis(5),
                Duration::from_millis(10),
                move |_cfg, _ext| {
                    Ok(IngressDrainMockPipeline {
                        raw_polls: Arc::clone(&polls_bg),
                        queued_ready: Arc::clone(&queued_bg),
                        still_started: Arc::clone(&still_started_bg),
                        cancel_still_calls: Arc::clone(&cancel_bg),
                        started_still: false,
                        frame_id: 0,
                    })
                },
            );
        });

        // Receive initial IDR -> sets `last_encoded_at`.
        let first = tokio::time::timeout(Duration::from_secs(2), v_rx.recv())
            .await
            .unwrap()
            .expect("initial IDR");
        assert_eq!(first.header.frame_id, 1);

        // Wait deterministically until Phase 1 still readback is actually armed (~17ms < 67ms
        // max-skip window), then spike pacer delay to 80ms (> 38ms) AND place a ready MFT output
        // into `queued_ready`!
        let still_deadline = Instant::now() + Duration::from_secs(1);
        while !still_started.load(Ordering::SeqCst) && Instant::now() < still_deadline {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(
            still_started.load(Ordering::SeqCst),
            "still readback should arm before ingress skip"
        );
        pacer_delay.store(80, Ordering::SeqCst);
        let polls_before = raw_polls.load(Ordering::SeqCst);
        queued_ready.lock().unwrap().push_back(EncodedVideoFrame {
            header: VideoFrameHeader {
                gop_id: 1,
                frame_id: 2,
                pts_us: 33_334,
                width: 1920,
                height: 1080,
                codec: VideoCodec::Hevc,
                flags: 0,
            },
            payload: Bytes::from_static(&[0x00, 0x00, 0x00, 0x01, 0x02]),
            encode_us: 900,
            acquired_at: Some(Instant::now()),
        });

        // Queued MFT output MUST drain promptly during ingress skip without invoking raw capture!
        let drained = tokio::time::timeout(Duration::from_millis(250), v_rx.recv())
            .await
            .expect("ready MFT frame must drain during ingress skip without stalling")
            .expect("drained frame");
        assert_eq!(drained.header.frame_id, 2);
        let polls_after = raw_polls.load(Ordering::SeqCst);
        assert!(
            polls_after <= polls_before + 1,
            "raw capture ingress should remain skipped while pacer_delay=80ms (polls {polls_before} -> {polls_after})"
        );
        assert!(
            cancel_still_calls.load(Ordering::SeqCst) >= 1,
            "pending still readback must be cancelled instead of wedged during ingress skip"
        );
        control.stop();
        handle.join().unwrap();

        // Part 2: `DroppedDisposable` MUST NOT refresh `last_encoded_at`!
        struct DisposableDropPipeline {
            polls: Arc<AtomicUsize>,
            emit_disposable: Arc<AtomicBool>,
            frame_id: u32,
        }
        impl CapturePipelineOps for DisposableDropPipeline {
            fn active_dimensions(&self) -> (u16, u16) {
                (1920, 1080)
            }
            fn active_codec(&self) -> VideoCodec {
                VideoCodec::Hevc
            }
            fn active_color_profile(&self) -> CaptureColorProfile {
                CaptureColorProfile::Sdr8Bit420Bt709
            }
            fn is_ten_bit(&self) -> bool {
                false
            }
            fn is_hardware_encoder(&self) -> bool {
                true
            }
            fn is_gpu_zero_copy(&self) -> bool {
                true
            }
            fn set_hide_cursor(&mut self, _hide: bool) {}
            fn set_bitrate_kbps(&mut self, _kbps: u32) {}
            fn poll_encoded_frame(
                &mut self,
                force_keyframe: bool,
            ) -> Result<Option<EncodedVideoFrame>> {
                self.polls.fetch_add(1, Ordering::SeqCst);
                self.frame_id += 1;
                let flags = if force_keyframe || self.frame_id == 1 {
                    vela_protocol::VIDEO_FLAG_KEYFRAME
                } else if self.emit_disposable.load(Ordering::SeqCst) {
                    vela_protocol::VIDEO_FLAG_DISPOSABLE
                } else {
                    0
                };
                Ok(Some(EncodedVideoFrame {
                    header: VideoFrameHeader {
                        gop_id: 1,
                        frame_id: self.frame_id,
                        pts_us: u64::from(self.frame_id) * 16_667,
                        width: 1920,
                        height: 1080,
                        codec: VideoCodec::Hevc,
                        flags,
                    },
                    payload: Bytes::from_static(&[0x00, 0x00, 0x00, 0x01, 0x02]),
                    encode_us: 500,
                    acquired_at: Some(Instant::now()),
                }))
            }
            fn poll_queued_encoded_frame(&mut self) -> Result<Option<EncodedVideoFrame>> {
                Ok(None)
            }
            fn capture_still_raw_into(
                &mut self,
                _out_buf: &mut Vec<u8>,
            ) -> Result<Option<(u32, u32, usize, u32)>> {
                Ok(None)
            }
        }

        let delay2 = Arc::new(AtomicU64::new(80));
        let ctrl2 = CaptureControl::new(60, 4_000, false);
        {
            let d = Arc::clone(&delay2);
            ctrl2.set_pacer_queue_delay_provider(Arc::new(move || d.load(Ordering::Relaxed)));
        }
        let polls2 = Arc::new(AtomicUsize::new(0));
        let emit_disp = Arc::new(AtomicBool::new(true));
        // Capacity 1: initial IDR sits unread in channel -> next unskipped disposable frame hits
        // `CaptureEnqueueOutcome::DroppedDisposable`!
        let (v_tx2, mut v_rx2) = tokio::sync::mpsc::channel::<EncodedVideoFrame>(1);
        let ctrl2_bg = Arc::clone(&ctrl2);
        let polls2_bg = Arc::clone(&polls2);
        let emit_disp_bg = Arc::clone(&emit_disp);
        let h2 = std::thread::spawn(move || {
            run_capture_loop_with_factory(
                CaptureConfig {
                    fps: 60,
                    ..CaptureConfig::default()
                },
                CaptureExtras::default(),
                ctrl2_bg,
                v_tx2,
                None,
                Duration::from_secs(60),
                Duration::from_millis(10),
                move |_cfg, _ext| {
                    Ok(DisposableDropPipeline {
                        polls: Arc::clone(&polls2_bg),
                        emit_disposable: Arc::clone(&emit_disp_bg),
                        frame_id: 0,
                    })
                },
            );
        });

        // Wait until the initial IDR is enqueued AND >=1 disposable frame has been dropped once
        // the 67ms max-skip window elapsed (polls >= 2 while frame 1 still fills channel cap=1).
        let wait_drop = Instant::now() + Duration::from_secs(2);
        while polls2.load(Ordering::SeqCst) < 2 && Instant::now() < wait_drop {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            polls2.load(Ordering::SeqCst) >= 2,
            "expected at least one DroppedDisposable attempt after max-skip window"
        );
        // Drain frame 1 now while pacer_delay is STILL 80ms: because DroppedDisposable did NOT
        // falsely refresh `last_encoded_at`, the next frame MUST arrive in << 67ms!
        let _f1 = v_rx2.recv().await.expect("frame 1");
        let drain_t0 = Instant::now();
        let f_next = tokio::time::timeout(Duration::from_millis(45), v_rx2.recv())
            .await
            .expect(
                "DroppedDisposable must NOT falsely reset last_encoded_at for another 67ms skip!",
            )
            .expect("next frame after drain");
        assert!(
            drain_t0.elapsed() < Duration::from_millis(45),
            "next frame arrived too slowly ({:?}), indicating last_encoded_at was refreshed on drop",
            drain_t0.elapsed()
        );
        assert!(f_next.header.frame_id >= 2);
        ctrl2.stop();
        h2.join().unwrap();
    }
}
