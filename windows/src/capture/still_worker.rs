//! Lossless 4:4:4 crisp still-frame PNG encoder (`StillFormat::Png`), 750ms idle debouncer
//! with adaptive thrash backoff, and off-thread [`StillFrameWorker`] matching macOS Vela's
//! Hybrid Still-Sharpness semantics without blinking-cursor video<->still strobing.
//!
//! During active video motion (`60–120fps`), [`StillFrameDebouncer::on_motion_frame`] records only
//! the latest `(gop_id, frame_id)` and timestamp with zero pixel touching or GPU readback. Once
//! the display stays visually still for `>= 750ms` (strictly above Windows's 530ms caret blink
//! and 500ms terminal/IDE cursor blink), [`StillFrameDebouncer::peek_due_still`] triggers a
//! single GPU-downscaled copy queued onto [`StillFrameWorker`], keeping the 120Hz capture thread
//! 100% free of 40–150ms PNG compression stalls.

use crate::png_util;
use anyhow::{Context, Result, bail};
use bytes::Bytes;
use std::borrow::Cow;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use vela_protocol::{StillFormat, StillFrameHeader};

/// Visual stillness duration before emitting a crisp lossless still overlay.
/// Strictly exceeds Windows's default 530ms caret blink and 500ms terminal/IDE cursor blink so
/// an idle editor or terminal never strobes between video and still PNGs.
pub const STILL_IDLE_DELAY: Duration = Duration::from_millis(750);

/// Motion arriving within `< 1.5s` of an emitted still counts as still/video thrashing (e.g.,
/// a 1 Hz clock tick or spinner interrupting the still overlay).
pub const STILL_THRASH_INTERRUPT_WINDOW: Duration = Duration::from_millis(1_500);

/// Undisturbed still lifetime (`>= 3.0s`) required to clear accumulated thrash backoff.
pub const STILL_THRASH_RECOVERY_WINDOW: Duration = Duration::from_millis(3_000);

/// First backed-off idle delay once `thrash_streak >= 2` (suppresses 1 Hz periodic updates).
pub const STILL_THRASH_BACKOFF_LEVEL1: Duration = Duration::from_millis(1_500);

/// Maximum backed-off idle delay under sustained periodic low-FPS updates (`thrash_streak >= 3`).
pub const STILL_THRASH_BACKOFF_MAX: Duration = Duration::from_millis(2_500);

/// Maximum long edge (in pixels) for emitted still-frame overlays.
/// Supports 1:1 Retina displays (2880x1800, 3200x2000, 3840x2160, 3840x2400) with zero
/// nearest-neighbor downscaling.
pub const STILL_MAX_LONG_EDGE: u32 = 3840;

/// WIC JPEG quality (`0.92`) used for WAN idle still-frame sharpen overlays (`StillFormat::Jpeg`),
/// keeping Retina text crisp while shrinking wire payloads from 2–4 MB PNG to ~200–400 KB.
pub const WAN_STILL_JPEG_QUALITY: f32 = 0.92;

/// Bitrate budget threshold (`15_000 kbps` = 15 Mbps) below which idle still overlays switch from
/// lossless 4:4:4 PNG to high-quality JPEG (`q=0.92`) to protect WAN / constrained links.
pub const STILL_WAN_BITRATE_THRESHOLD_KBPS: u32 = 15_000;

/// Returns `true` when idle still overlays should encode high-quality JPEG (`q=0.92`) instead of
/// lossless 4:4:4 PNG to avoid multi-megabyte bursts over WAN or constrained links.
#[inline]
pub fn should_use_wan_still_jpeg(is_wan: bool, target_bitrate_kbps: u32) -> bool {
    is_wan || target_bitrate_kbps < STILL_WAN_BITRATE_THRESHOLD_KBPS
}

/// Maximum long edge (in pixels) for Winlogon lock-screen preview frames (1080p cap keeps
/// sign-in UI crisp while shrinking payload size and WAN bandwidth by ~15–30x vs 4K/2.5K PNG).
pub const LOCK_STILL_MAX_LONG_EDGE: u32 = 1920;

/// WIC JPEG quality (`0.80`) used for Winlogon lock-screen previews (`StillFormat::Jpeg`),
/// falling back cleanly to opaque PNG when WIC JPEG is unavailable.
pub const LOCK_STILL_JPEG_QUALITY: f32 = 0.80;

/// WIC JPEG quality (`0.82`) used for on-demand `SnapshotRequest` captures (`StillFormat::Jpeg`),
/// balancing crisp UI text with ~15-25x smaller wire payloads vs CPU PNG.
pub const ON_DEMAND_SNAPSHOT_JPEG_QUALITY: f32 = 0.82;

/// Maximum encoded PNG payload size (6 MiB safety guard matching transport/mobile memory budgets).
pub const STILL_MAX_PAYLOAD_BYTES: usize = 6 * 1024 * 1024;

/// Encoded still-frame overlay ready for `VelaSession::send_still_frame`.
#[derive(Clone, Debug)]
pub struct EncodedStillFrame {
    pub header: StillFrameHeader,
    pub payload: Bytes,
}

/// Encodes a top-down BGRA8 pixel buffer into a valid, lossless RGBA PNG byte stream using
/// the shared [`crate::png_util::encode_bgra_to_png`] helper (`Sub` filter + `flate2` fast).
pub fn encode_bgra_to_png(bgra: &[u8], width: u32, height: u32, stride: usize) -> Result<Bytes> {
    png_util::encode_bgra_to_png(bgra, width, height, stride, false)
}

/// Computes aspect-preserving dimensions capped at `max_long_edge` (never upscaling).
pub fn cap_still_dimensions(src_w: u32, src_h: u32, max_long_edge: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 {
        return (0, 0);
    }
    let cap = max_long_edge.clamp(2, STILL_MAX_LONG_EDGE);
    let long = src_w.max(src_h);
    if long <= cap {
        return (src_w, src_h);
    }
    let scale = f64::from(cap) / f64::from(long);
    let out_w = ((f64::from(src_w) * scale).round() as u32).clamp(2, cap);
    let out_h = ((f64::from(src_h) * scale).round() as u32).clamp(2, cap);
    (out_w, out_h)
}

/// Downscales a top-down BGRA8 frame via 2x2/bilinear-free point sampling only when `src_w` or
/// `src_h` exceeds `max_long_edge`. Returns a zero-copy borrow when already within budget.
fn downscale_bgra_if_needed<'a>(
    bgra: &'a [u8],
    src_w: u32,
    src_h: u32,
    stride: usize,
    max_long_edge: u32,
) -> Result<(Cow<'a, [u8]>, u32, u32, usize)> {
    let (out_w, out_h) = cap_still_dimensions(src_w, src_h, max_long_edge);
    if out_w == 0 || out_h == 0 {
        bail!("invalid still frame dimensions: {src_w}x{src_h}");
    }
    let src_row_bytes = usize::try_from(src_w)
        .ok()
        .and_then(|w| w.checked_mul(4))
        .context("source row byte overflow")?;
    if stride < src_row_bytes {
        bail!("BGRA stride {stride} is smaller than width*4 ({src_row_bytes})");
    }
    let required = (src_h as usize - 1)
        .checked_mul(stride)
        .and_then(|v| v.checked_add(src_row_bytes))
        .context("source buffer size overflow")?;
    if bgra.len() < required {
        bail!(
            "BGRA buffer too short: got {} bytes, need at least {required}",
            bgra.len()
        );
    }

    if out_w == src_w && out_h == src_h {
        return Ok((Cow::Borrowed(bgra), src_w, src_h, stride));
    }

    let out_stride = (out_w as usize) * 4;
    let mut scaled = vec![0u8; out_stride * (out_h as usize)];
    for dy in 0..out_h {
        let sy = ((u64::from(dy) * u64::from(src_h)) / u64::from(out_h)).min(u64::from(src_h - 1))
            as usize;
        let src_row = &bgra[sy * stride..sy * stride + src_row_bytes];
        let dst_row = &mut scaled[(dy as usize) * out_stride..(dy as usize + 1) * out_stride];
        for dx in 0..out_w {
            let sx = ((u64::from(dx) * u64::from(src_w)) / u64::from(out_w))
                .min(u64::from(src_w - 1)) as usize;
            let s0 = sx * 4;
            let d0 = (dx as usize) * 4;
            dst_row[d0..d0 + 4].copy_from_slice(&src_row[s0..s0 + 4]);
        }
    }
    Ok((Cow::Owned(scaled), out_w, out_h, out_stride))
}

/// Builds a complete [`EncodedStillFrame`] (`StillFormat::Png`) from a BGRA8 desktop capture,
/// capping dimensions at `max_long_edge` (never above [`STILL_MAX_LONG_EDGE`]), normalizing alpha
/// to opaque `255` (required for GDI `GetDIBits` / D3D11 desktop textures), and enforcing the
/// [`STILL_MAX_PAYLOAD_BYTES`] (6 MiB) safety guard.
pub fn build_still_frame_png(
    gop_id: u32,
    frame_id: u32,
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    stride: usize,
    max_long_edge: u32,
) -> Result<EncodedStillFrame> {
    let (buf, out_w, out_h, out_stride) =
        downscale_bgra_if_needed(bgra, src_w, src_h, stride, max_long_edge)?;
    let width = u16::try_from(out_w).context("still frame width exceeds u16::MAX")?;
    let height = u16::try_from(out_h).context("still frame height exceeds u16::MAX")?;
    let payload = png_util::encode_bgra_to_png(&buf, out_w, out_h, out_stride, true)?;
    if payload.len() > STILL_MAX_PAYLOAD_BYTES {
        bail!(
            "encoded still PNG {} bytes exceeds {} byte guard ({width}x{height})",
            payload.len(),
            STILL_MAX_PAYLOAD_BYTES
        );
    }
    Ok(EncodedStillFrame {
        header: StillFrameHeader {
            gop_id,
            frame_id,
            width,
            height,
            format: StillFormat::Png,
        },
        payload,
    })
}

/// Builds an idle still-frame overlay for the active transport path:
/// - On LAN (`!is_wan`): lossless 4:4:4 `StillFormat::Png`.
/// - On WAN (`is_wan`): high-quality `StillFormat::Jpeg` (`q=0.92`) via `jpeg_encoder` (~200–400 KB
///   so WAN still-sharpen arrives in <120ms without congesting Tailscale/4G), falling back cleanly
///   to lossless `StillFormat::Png` if WIC JPEG is unavailable or fails.
#[allow(clippy::too_many_arguments)]
pub fn build_still_frame_for_path_with<J>(
    gop_id: u32,
    frame_id: u32,
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    stride: usize,
    max_long_edge: u32,
    is_wan: bool,
    jpeg_encoder: J,
) -> Result<EncodedStillFrame>
where
    J: FnOnce(&[u8], u32, u32, usize, f32) -> Result<Vec<u8>>,
{
    if !is_wan {
        return build_still_frame_png(gop_id, frame_id, bgra, src_w, src_h, stride, max_long_edge);
    }
    build_on_demand_snapshot_with(
        gop_id,
        frame_id,
        bgra,
        src_w,
        src_h,
        stride,
        max_long_edge,
        StillFormat::Jpeg,
        WAN_STILL_JPEG_QUALITY,
        jpeg_encoder,
    )
}

/// Builds an idle still-frame overlay using lossless PNG on LAN and native Windows WIC JPEG
/// (`q=0.92`, PNG fallback) on WAN.
#[allow(clippy::too_many_arguments)]
pub fn build_still_frame_for_path(
    gop_id: u32,
    frame_id: u32,
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    stride: usize,
    max_long_edge: u32,
    is_wan: bool,
) -> Result<EncodedStillFrame> {
    build_still_frame_for_path_with(
        gop_id,
        frame_id,
        bgra,
        src_w,
        src_h,
        stride,
        max_long_edge,
        is_wan,
        png_util::encode_bgra_to_jpeg,
    )
}

/// Builds a compact Winlogon lock-screen [`EncodedStillFrame`] capped at `max_long_edge`
/// (default [`LOCK_STILL_MAX_LONG_EDGE`] = 1920px), encoding as `StillFormat::Jpeg` via
/// `jpeg_encoder` when valid and within [`STILL_MAX_PAYLOAD_BYTES`], and transparently falling
/// back to opaque `StillFormat::Png` on failure or non-Windows hosts.
#[allow(clippy::too_many_arguments)]
pub fn build_lock_screen_still_frame_with<J>(
    gop_id: u32,
    frame_id: u32,
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    stride: usize,
    max_long_edge: u32,
    jpeg_quality: f32,
    jpeg_encoder: J,
) -> Result<EncodedStillFrame>
where
    J: FnOnce(&[u8], u32, u32, usize, f32) -> Result<Vec<u8>>,
{
    let capped_edge = max_long_edge.clamp(2, LOCK_STILL_MAX_LONG_EDGE);
    let (buf, out_w, out_h, out_stride) =
        downscale_bgra_if_needed(bgra, src_w, src_h, stride, capped_edge)?;
    let width = u16::try_from(out_w).context("lock still frame width exceeds u16::MAX")?;
    let height = u16::try_from(out_h).context("lock still frame height exceeds u16::MAX")?;
    let q = png_util::clamp_jpeg_quality(jpeg_quality);

    if let Ok(jpeg) = jpeg_encoder(&buf, out_w, out_h, out_stride, q)
        && png_util::is_valid_jpeg_bytes(&jpeg)
        && jpeg.len() <= STILL_MAX_PAYLOAD_BYTES
    {
        return Ok(EncodedStillFrame {
            header: StillFrameHeader {
                gop_id,
                frame_id,
                width,
                height,
                format: StillFormat::Jpeg,
            },
            payload: Bytes::from(jpeg),
        });
    }

    let payload = png_util::encode_bgra_to_png(&buf, out_w, out_h, out_stride, true)?;
    if payload.len() > STILL_MAX_PAYLOAD_BYTES {
        bail!(
            "encoded lock still PNG {} bytes exceeds {} byte guard ({width}x{height})",
            payload.len(),
            STILL_MAX_PAYLOAD_BYTES
        );
    }
    Ok(EncodedStillFrame {
        header: StillFrameHeader {
            gop_id,
            frame_id,
            width,
            height,
            format: StillFormat::Png,
        },
        payload,
    })
}

/// Builds an on-demand snapshot [`EncodedStillFrame`] for `ControlMessage::SnapshotRequest`,
/// honoring `StillFormat::Png` losslessly when requested, encoding `StillFormat::Jpeg` (and
/// `StillFormat::WebP` fallback on Windows) via `jpeg_encoder` at `jpeg_quality` with clean
/// fallback to opaque `StillFormat::Png` if JPEG encoding fails or exceeds payload limits.
#[allow(clippy::too_many_arguments)]
pub fn build_on_demand_snapshot_with<J>(
    gop_id: u32,
    frame_id: u32,
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    stride: usize,
    max_long_edge: u32,
    format: StillFormat,
    jpeg_quality: f32,
    jpeg_encoder: J,
) -> Result<EncodedStillFrame>
where
    J: FnOnce(&[u8], u32, u32, usize, f32) -> Result<Vec<u8>>,
{
    let (buf, out_w, out_h, out_stride) =
        downscale_bgra_if_needed(bgra, src_w, src_h, stride, max_long_edge)?;
    let width = u16::try_from(out_w).context("snapshot width exceeds u16::MAX")?;
    let height = u16::try_from(out_h).context("snapshot height exceeds u16::MAX")?;

    if matches!(format, StillFormat::Jpeg | StillFormat::WebP) {
        let q = png_util::clamp_jpeg_quality(jpeg_quality);
        if let Ok(jpeg) = jpeg_encoder(&buf, out_w, out_h, out_stride, q)
            && png_util::is_valid_jpeg_bytes(&jpeg)
            && jpeg.len() <= STILL_MAX_PAYLOAD_BYTES
        {
            return Ok(EncodedStillFrame {
                header: StillFrameHeader {
                    gop_id,
                    frame_id,
                    width,
                    height,
                    format: StillFormat::Jpeg,
                },
                payload: Bytes::from(jpeg),
            });
        }
    }

    let payload = png_util::encode_bgra_to_png(&buf, out_w, out_h, out_stride, true)?;
    if payload.len() > STILL_MAX_PAYLOAD_BYTES {
        bail!(
            "encoded snapshot PNG {} bytes exceeds {} byte guard ({width}x{height})",
            payload.len(),
            STILL_MAX_PAYLOAD_BYTES
        );
    }
    Ok(EncodedStillFrame {
        header: StillFrameHeader {
            gop_id,
            frame_id,
            width,
            height,
            format: StillFormat::Png,
        },
        payload,
    })
}

/// Builds an on-demand snapshot [`EncodedStillFrame`] using native Windows WIC JPEG at quality
/// `0.82` for `StillFormat::Jpeg` (and `StillFormat::WebP` fallback), falling back cleanly to
/// opaque PNG on WIC failure, and honoring `StillFormat::Png` losslessly when requested.
#[allow(clippy::too_many_arguments)]
pub fn build_on_demand_snapshot(
    gop_id: u32,
    frame_id: u32,
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    stride: usize,
    max_long_edge: u32,
    format: StillFormat,
) -> Result<EncodedStillFrame> {
    build_on_demand_snapshot_with(
        gop_id,
        frame_id,
        bgra,
        src_w,
        src_h,
        stride,
        max_long_edge,
        format,
        ON_DEMAND_SNAPSHOT_JPEG_QUALITY,
        png_util::encode_bgra_to_jpeg,
    )
}

/// Builds a compact Winlogon lock-screen [`EncodedStillFrame`] (1080p cap, native Windows WIC
/// `StillFormat::Jpeg` at quality `0.80` with automatic `StillFormat::Png` fallback).
pub fn build_lock_screen_still_frame(
    gop_id: u32,
    frame_id: u32,
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    stride: usize,
) -> Result<EncodedStillFrame> {
    build_lock_screen_still_frame_with(
        gop_id,
        frame_id,
        bgra,
        src_w,
        src_h,
        stride,
        LOCK_STILL_MAX_LONG_EDGE,
        LOCK_STILL_JPEG_QUALITY,
        png_util::encode_bgra_to_jpeg,
    )
}

/// Pure-Rust visual-stillness debouncer (`750ms` default + adaptive thrash backoff up to `2500ms`)
/// preventing blinking carets (530ms) and 1 Hz clocks/spinners from strobing video<->still.
#[derive(Clone, Debug)]
pub struct StillFrameDebouncer {
    idle_delay: Duration,
    last_motion_at: Option<Instant>,
    last_gop_id: u32,
    last_frame_id: u32,
    last_emitted: Option<(u32, u32)>,
    last_emitted_at: Option<Instant>,
    thrash_streak: u32,
}

impl Default for StillFrameDebouncer {
    fn default() -> Self {
        Self::new()
    }
}

impl StillFrameDebouncer {
    /// Creates a debouncer with the standard 750ms idle threshold and adaptive thrash backoff.
    pub fn new() -> Self {
        Self::with_delay(STILL_IDLE_DELAY)
    }

    /// Creates a debouncer with a custom base idle threshold (custom delays `< 250ms` stay
    /// unscaled for deterministic fast unit tests).
    pub fn with_delay(idle_delay: Duration) -> Self {
        Self {
            idle_delay,
            last_motion_at: None,
            last_gop_id: 0,
            last_frame_id: 0,
            last_emitted: None,
            last_emitted_at: None,
            thrash_streak: 0,
        }
    }

    /// Computes the active idle delay accounting for adaptive thrash backoff (`750ms -> 1500ms -> 2500ms`).
    #[inline]
    pub fn effective_idle_delay(&self) -> Duration {
        if self.idle_delay < Duration::from_millis(250) || self.thrash_streak < 2 {
            return self.idle_delay;
        }
        if self.thrash_streak == 2 {
            self.idle_delay.max(STILL_THRASH_BACKOFF_LEVEL1)
        } else {
            self.idle_delay.max(STILL_THRASH_BACKOFF_MAX)
        }
    }

    /// Records an emitted motion video frame, updates adaptive thrash state against the previous
    /// still emission (if any), and resets the visual-stillness timer.
    #[inline]
    pub fn on_motion_frame(&mut self, gop_id: u32, frame_id: u32, now: Instant) {
        if let Some(emitted_at) = self.last_emitted_at.take()
            && let Some(survived) = now.checked_duration_since(emitted_at)
        {
            if survived < STILL_THRASH_INTERRUPT_WINDOW {
                self.thrash_streak = self.thrash_streak.saturating_add(1);
            } else if survived >= STILL_THRASH_RECOVERY_WINDOW {
                self.thrash_streak = 0;
            }
        }
        self.last_motion_at = Some(now);
        self.last_gop_id = gop_id;
        self.last_frame_id = frame_id;
    }

    /// Checks whether a still frame is due at `now` WITHOUT marking it emitted yet.
    /// Call [`Self::mark_emitted`] / [`Self::mark_emitted_at`] strictly after queuing onto the encoder.
    #[inline]
    pub fn peek_due_still(&self, now: Instant) -> Option<(u32, u32)> {
        let last_at = self.last_motion_at?;
        let candidate = (self.last_gop_id, self.last_frame_id);
        if self.last_emitted == Some(candidate) {
            return None;
        }
        let elapsed = now.checked_duration_since(last_at)?;
        (elapsed >= self.effective_idle_delay()).then_some(candidate)
    }

    /// Marks `(gop_id, frame_id)` as emitted at `now` so it will not be re-queued until new
    /// motion arrives and so adaptive thrash tracking can measure how long the still survived.
    #[inline]
    pub fn mark_emitted_at(&mut self, gop_id: u32, frame_id: u32, now: Instant) {
        self.last_emitted = Some((gop_id, frame_id));
        self.last_emitted_at = Some(now);
    }

    /// Marks `(gop_id, frame_id)` as emitted at `Instant::now()`.
    #[inline]
    pub fn mark_emitted(&mut self, gop_id: u32, frame_id: u32) {
        self.mark_emitted_at(gop_id, frame_id, Instant::now());
    }

    /// Returns `Some((gop_id, frame_id))` ONCE when `now` is at least `effective_idle_delay()`
    /// past the last recorded motion frame and that exact `(gop_id, frame_id)` has not yet been emitted.
    #[inline]
    pub fn should_emit_still(&mut self, now: Instant) -> Option<(u32, u32)> {
        let candidate = self.peek_due_still(now)?;
        self.mark_emitted_at(candidate.0, candidate.1, now);
        Some(candidate)
    }

    /// Clears all motion, emission, and adaptive thrash history (call when capture stream restarts).
    pub fn reset(&mut self) {
        self.last_motion_at = None;
        self.last_gop_id = 0;
        self.last_frame_id = 0;
        self.last_emitted = None;
        self.last_emitted_at = None;
        self.thrash_streak = 0;
    }

    /// Returns the currently active idle delay (base delay or backed-off thrash delay).
    pub fn idle_delay(&self) -> Duration {
        self.effective_idle_delay()
    }

    /// Returns the consecutive rapid-still-interruption count.
    pub fn thrash_streak(&self) -> u32 {
        self.thrash_streak
    }
}

/// Raw BGRA still-frame job handed from the capture thread to [`StillFrameWorker`] for off-thread
/// PNG/JPEG compression (zero 40-150ms stalls on the 60-120fps capture loop).
#[derive(Debug)]
pub struct StillEncodeJob {
    pub gop_id: u32,
    pub frame_id: u32,
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub max_long_edge: u32,
    pub is_wan: bool,
    pub bgra: Vec<u8>,
}

struct StillWorkerState {
    pending: Option<StillEncodeJob>,
    busy: bool,
    shutdown: bool,
    buffer_pool: Vec<Vec<u8>>,
}

/// Dedicated background OS thread that encodes crisp lossless still PNGs off the capture thread
/// and recycles BGRA scratch buffers to avoid repeated multi-megabyte heap allocations.
pub struct StillFrameWorker {
    shared: Arc<(Mutex<StillWorkerState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl StillFrameWorker {
    /// Spawns the background still-frame encoder feeding `still_tx`.
    pub fn spawn(still_tx: tokio::sync::mpsc::Sender<EncodedStillFrame>) -> Self {
        let shared = Arc::new((
            Mutex::new(StillWorkerState {
                pending: None,
                busy: false,
                shutdown: false,
                buffer_pool: Vec::with_capacity(2),
            }),
            Condvar::new(),
        ));
        let bg = Arc::clone(&shared);
        let handle = std::thread::Builder::new()
            .name("vela-win-still-enc".to_string())
            .spawn(move || {
                let (lock, cv) = &*bg;
                loop {
                    let mut job = {
                        let Ok(mut st) = lock.lock() else {
                            break;
                        };
                        loop {
                            if let Some(j) = st.pending.take() {
                                st.busy = true;
                                break j;
                            }
                            if st.shutdown {
                                return;
                            }
                            st = match cv.wait(st) {
                                Ok(g) => g,
                                Err(_) => return,
                            };
                        }
                    };

                    if !still_tx.is_closed() {
                        match build_still_frame_for_path(
                            job.gop_id,
                            job.frame_id,
                            &job.bgra,
                            job.width,
                            job.height,
                            job.stride,
                            job.max_long_edge,
                            job.is_wan,
                        ) {
                            Ok(still) => {
                                tracing::debug!(
                                    "[vela-win-still-enc] encoded idle still {:?} (wan={}): gop={} id={} {}x{} bytes={}",
                                    still.header.format,
                                    job.is_wan,
                                    still.header.gop_id,
                                    still.header.frame_id,
                                    still.header.width,
                                    still.header.height,
                                    still.payload.len()
                                );
                                let _ = still_tx.try_send(still);
                            }
                            Err(err) => {
                                tracing::debug!(
                                    "[vela-win-still-enc] still encode skipped: {err:#}"
                                );
                            }
                        }
                    }

                    job.bgra.clear();
                    if let Ok(mut st) = lock.lock() {
                        st.busy = false;
                        if st.buffer_pool.len() < 2 {
                            st.buffer_pool.push(job.bgra);
                        }
                    }
                }
            })
            .ok();

        Self { shared, handle }
    }

    /// Returns `true` while the background encoder is busy or has a job queued.
    pub fn is_busy(&self) -> bool {
        self.shared
            .0
            .lock()
            .map(|st| st.busy || st.pending.is_some())
            .unwrap_or(true)
    }

    /// Borrows a recycled BGRA scratch buffer (or returns an empty `Vec` on first use).
    pub fn acquire_buffer(&self) -> Vec<u8> {
        self.shared
            .0
            .lock()
            .ok()
            .and_then(|mut st| st.buffer_pool.pop())
            .unwrap_or_default()
    }

    /// Returns an unused BGRA scratch buffer to the pool if capture was skipped or failed.
    pub fn recycle_buffer(&self, mut buf: Vec<u8>) {
        buf.clear();
        if let Ok(mut st) = self.shared.0.lock()
            && st.buffer_pool.len() < 2
        {
            st.buffer_pool.push(buf);
        }
    }

    /// Attempts to queue `job` non-blockingly. Returns `Ok(())` when queued (caller should then
    /// mark the debouncer as emitted) or `Err(job)` if the encoder is busy or shutting down.
    pub fn try_submit(&self, job: StillEncodeJob) -> std::result::Result<(), StillEncodeJob> {
        let (lock, cv) = &*self.shared;
        let Ok(mut st) = lock.lock() else {
            return Err(job);
        };
        if st.shutdown || st.busy || st.pending.is_some() {
            return Err(job);
        }
        st.pending = Some(job);
        cv.notify_one();
        Ok(())
    }

    /// Shuts down and joins the background still encoder thread cleanly.
    pub fn stop(&mut self) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.shutdown = true;
            st.pending = None;
            cv.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for StillFrameWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::png_util::PNG_SIGNATURE;
    use flate2::read::ZlibDecoder;
    use std::io::Read;

    /// Parses PNG chunks, verifies signature + every CRC32, and returns `(width, height, color_type, idat_bytes)`.
    fn parse_and_verify_png(png: &[u8]) -> (u32, u32, u8, Vec<u8>) {
        assert!(png.len() >= 8, "PNG shorter than signature");
        assert_eq!(&png[..8], &PNG_SIGNATURE, "invalid PNG signature");

        let mut pos = 8usize;
        let mut width = 0u32;
        let mut height = 0u32;
        let mut color_type = 0u8;
        let mut saw_ihdr = false;
        let mut saw_iend = false;
        let mut idat = Vec::new();

        while pos < png.len() {
            assert!(pos + 12 <= png.len(), "truncated PNG chunk header");
            let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
            let chunk_type: [u8; 4] = png[pos + 4..pos + 8].try_into().unwrap();
            let data_start = pos + 8;
            let data_end = data_start + len;
            assert!(data_end + 4 <= png.len(), "truncated PNG chunk body");
            let data = &png[data_start..data_end];
            let stored_crc = u32::from_be_bytes(png[data_end..data_end + 4].try_into().unwrap());
            let calc_crc = png_util::crc32_png(&chunk_type, data);
            assert_eq!(
                stored_crc,
                calc_crc,
                "CRC32 mismatch on chunk {:?}",
                std::str::from_utf8(&chunk_type)
            );

            match &chunk_type {
                b"IHDR" => {
                    assert_eq!(len, 13);
                    width = u32::from_be_bytes(data[0..4].try_into().unwrap());
                    height = u32::from_be_bytes(data[4..8].try_into().unwrap());
                    assert_eq!(data[8], 8, "expected 8-bit depth");
                    color_type = data[9];
                    assert_eq!(data[10], 0, "expected deflate compression");
                    assert_eq!(data[11], 0, "expected adaptive filter method");
                    assert_eq!(data[12], 0, "expected non-interlaced");
                    saw_ihdr = true;
                }
                b"IDAT" => {
                    assert!(saw_ihdr, "IDAT before IHDR");
                    idat.extend_from_slice(data);
                }
                b"IEND" => {
                    assert_eq!(len, 0);
                    saw_iend = true;
                }
                _ => {}
            }
            pos = data_end + 4;
        }

        assert!(saw_ihdr, "missing IHDR");
        assert!(saw_iend, "missing IEND");
        assert!(!idat.is_empty(), "missing IDAT payload");
        (width, height, color_type, idat)
    }

    /// Reconstructs RGBA pixels from zlib-compressed PNG scanlines (supporting None + Sub filters).
    fn decode_png_rgba(png: &[u8]) -> (u32, u32, Vec<u8>) {
        let (w, h, color_type, idat) = parse_and_verify_png(png);
        assert_eq!(color_type, 6, "expected RGBA color type 6");
        let mut raw = Vec::new();
        ZlibDecoder::new(idat.as_slice())
            .read_to_end(&mut raw)
            .expect("zlib decompress IDAT");

        let row_bytes = (w as usize) * 4;
        assert_eq!(raw.len(), (h as usize) * (1 + row_bytes));

        let mut rgba = vec![0u8; (h as usize) * row_bytes];
        for y in 0..(h as usize) {
            let filter = raw[y * (1 + row_bytes)];
            let src = &raw[y * (1 + row_bytes) + 1..(y + 1) * (1 + row_bytes)];
            let dst = &mut rgba[y * row_bytes..(y + 1) * row_bytes];
            match filter {
                0 => dst.copy_from_slice(src),
                1 => {
                    for i in 0..row_bytes {
                        let left = if i >= 4 { dst[i - 4] } else { 0 };
                        dst[i] = src[i].wrapping_add(left);
                    }
                }
                other => panic!("unexpected PNG filter byte {other}"),
            }
        }
        (w, h, rgba)
    }

    #[test]
    fn encode_bgra_to_png_roundtrips_pixels_with_padded_stride() {
        let w = 4u32;
        let h = 3u32;
        let stride = 24usize;
        let mut bgra = vec![0xAAu8; stride * (h as usize)];
        let mut expected_rgba = Vec::with_capacity((w * h * 4) as usize);

        for y in 0..h {
            for x in 0..w {
                let b = ((x * 50 + y * 10) & 0xFF) as u8;
                let g = ((x * 20 + y * 70) & 0xFF) as u8;
                let r = ((255 - x * 40) & 0xFF) as u8;
                let a = if (x + y) % 2 == 0 { 255 } else { 180 };
                let off = (y as usize) * stride + (x as usize) * 4;
                bgra[off] = b;
                bgra[off + 1] = g;
                bgra[off + 2] = r;
                bgra[off + 3] = a;
                expected_rgba.extend_from_slice(&[r, g, b, a]);
            }
        }

        let png = encode_bgra_to_png(&bgra, w, h, stride).expect("encode PNG");
        let (dw, dh, decoded_rgba) = decode_png_rgba(&png);
        assert_eq!((dw, dh), (w, h));
        assert_eq!(decoded_rgba, expected_rgba);
    }

    #[test]
    fn encode_bgra_to_png_compresses_desktop_like_image_strongly() {
        let w = 640u32;
        let h = 360u32;
        let stride = (w as usize) * 4;
        let mut bgra = vec![0u8; stride * (h as usize)];
        for y in 0..h {
            for x in 0..w {
                let off = (y as usize) * stride + (x as usize) * 4;
                let (b, g, r) = if y < 32 {
                    (40, 38, 36)
                } else if x < 120 {
                    (32, 30, 28)
                } else if y % 18 == 0 && (x % 7 == 0 || x % 7 == 1) {
                    (220, 220, 220)
                } else {
                    (24, 24, 24)
                };
                bgra[off] = b;
                bgra[off + 1] = g;
                bgra[off + 2] = r;
                bgra[off + 3] = 255;
            }
        }

        let raw_bytes = (w * h * 4) as usize;
        let png = encode_bgra_to_png(&bgra, w, h, stride).expect("encode desktop PNG");
        assert!(
            png.len() * 10 < raw_bytes,
            "expected >=10x compression on desktop UI frame, got {} vs raw {}",
            png.len(),
            raw_bytes
        );

        let (dw, dh, decoded) = decode_png_rgba(&png);
        assert_eq!((dw, dh), (w, h));
        assert_eq!(&decoded[0..4], &[36, 38, 40, 255]);
    }

    #[test]
    fn encode_bgra_to_png_rejects_invalid_dimensions_and_short_buffers() {
        assert!(encode_bgra_to_png(&[0u8; 16], 0, 2, 8).is_err());
        assert!(encode_bgra_to_png(&[0u8; 16], 2, 0, 8).is_err());
        assert!(encode_bgra_to_png(&[0u8; 16], 4, 2, 12).is_err());
        assert!(encode_bgra_to_png(&[0u8; 12], 2, 2, 8).is_err());
    }

    #[test]
    fn build_still_frame_png_preserves_retina_4k_caps_5k_and_forces_opaque_alpha() {
        assert_eq!(STILL_MAX_LONG_EDGE, 3840);
        // Zero point-downscale for 1:1 Retina and 4K resolutions:
        for (w, h) in [(2880u32, 1800u32), (3200, 2000), (3840, 2160), (3840, 2400)] {
            assert_eq!(cap_still_dimensions(w, h, STILL_MAX_LONG_EDGE), (w, h));
        }

        // 2880x1800 Retina frame encodes 1:1 without downscaling and forces opaque alpha.
        let src_w = 2880u32;
        let src_h = 1800u32;
        let stride = (src_w as usize) * 4;
        let mut bgra = vec![0u8; stride * (src_h as usize)];
        for px in bgra.as_chunks_mut::<4>().0 {
            px[0] = 10;
            px[1] = 20;
            px[2] = 30;
            px[3] = 0;
        }

        let still = build_still_frame_png(7, 42, &bgra, src_w, src_h, stride, STILL_MAX_LONG_EDGE)
            .expect("build 1:1 Retina still frame");
        assert_eq!(still.header.gop_id, 7);
        assert_eq!(still.header.frame_id, 42);
        assert_eq!(still.header.width, 2880);
        assert_eq!(still.header.height, 1800);
        assert_eq!(still.header.format, StillFormat::Png);
        assert!(still.payload.len() <= STILL_MAX_PAYLOAD_BYTES);

        let (dw, dh, rgba) = decode_png_rgba(&still.payload);
        assert_eq!((dw, dh), (2880, 1800));
        assert_eq!(&rgba[0..4], &[30, 20, 10, 255]);

        // Above 3840px (e.g. 5K 5120x2880) still caps cleanly to 3840x2160.
        assert_eq!(
            cap_still_dimensions(5120, 2880, STILL_MAX_LONG_EDGE),
            (3840, 2160)
        );
    }

    #[test]
    fn build_still_frame_for_path_selects_lan_png_vs_wan_high_q_jpeg_and_fallback() {
        assert!(!should_use_wan_still_jpeg(false, 25_000));
        assert!(!should_use_wan_still_jpeg(
            false,
            STILL_WAN_BITRATE_THRESHOLD_KBPS
        ));
        assert!(should_use_wan_still_jpeg(
            false,
            STILL_WAN_BITRATE_THRESHOLD_KBPS - 1
        ));
        assert!(should_use_wan_still_jpeg(true, 45_000));

        let src_w = 2880u32;
        let src_h = 1800u32;
        let stride = (src_w as usize) * 4;
        let bgra = vec![0x55u8; stride * (src_h as usize)];
        let fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0xFF, 0xD9];

        // 1. LAN (!is_wan) -> lossless 4:4:4 PNG at 1:1 2880x1800, never calls JPEG encoder.
        let mut jpeg_called = false;
        let lan_still = build_still_frame_for_path_with(
            4,
            10,
            &bgra,
            src_w,
            src_h,
            stride,
            STILL_MAX_LONG_EDGE,
            false,
            |_buf, _w, _h, _stride, _q| {
                jpeg_called = true;
                Ok(fake_jpeg.clone())
            },
        )
        .expect("LAN PNG still");
        assert!(!jpeg_called);
        assert_eq!(lan_still.header.format, StillFormat::Png);
        assert_eq!(
            (lan_still.header.width, lan_still.header.height),
            (2880, 1800)
        );
        assert_eq!(&lan_still.payload[..8], &PNG_SIGNATURE);

        // 2. WAN (is_wan) -> high-quality JPEG (q=0.92) at 1:1 2880x1800.
        let mut seen_dims = (0u32, 0u32);
        let mut seen_q = 0.0f32;
        let wan_still = build_still_frame_for_path_with(
            4,
            11,
            &bgra,
            src_w,
            src_h,
            stride,
            STILL_MAX_LONG_EDGE,
            true,
            |_buf, w, h, _stride, q| {
                seen_dims = (w, h);
                seen_q = q;
                Ok(fake_jpeg.clone())
            },
        )
        .expect("WAN JPEG still");
        assert_eq!(seen_dims, (2880, 1800));
        assert!((seen_q - WAN_STILL_JPEG_QUALITY).abs() < 1e-6);
        assert_eq!(wan_still.header.format, StillFormat::Jpeg);
        assert_eq!(
            (wan_still.header.width, wan_still.header.height),
            (2880, 1800)
        );
        assert_eq!(wan_still.payload.as_ref(), fake_jpeg.as_slice());

        // 3. WAN fallback -> falls back cleanly to lossless PNG if WIC JPEG fails.
        let wan_fallback = build_still_frame_for_path_with(
            4,
            12,
            &bgra,
            src_w,
            src_h,
            stride,
            STILL_MAX_LONG_EDGE,
            true,
            |_buf, _w, _h, _stride, _q| anyhow::bail!("simulated WIC failure"),
        )
        .expect("WAN JPEG->PNG fallback");
        assert_eq!(wan_fallback.header.format, StillFormat::Png);
        assert_eq!(&wan_fallback.payload[..8], &PNG_SIGNATURE);
    }

    #[test]
    fn still_frame_debouncer_enforces_750ms_threshold_dedup_and_reset() {
        assert_eq!(STILL_IDLE_DELAY, Duration::from_millis(750));
        let t0 = Instant::now();
        let mut debouncer = StillFrameDebouncer::new();

        assert_eq!(debouncer.should_emit_still(t0), None);
        assert_eq!(
            debouncer.should_emit_still(t0 + Duration::from_secs(1)),
            None
        );

        debouncer.on_motion_frame(1, 10, t0);
        assert_eq!(
            debouncer.should_emit_still(t0 + Duration::from_millis(749)),
            None
        );

        let t1 = t0 + Duration::from_millis(500);
        debouncer.on_motion_frame(1, 11, t1);
        assert_eq!(
            debouncer.should_emit_still(t0 + Duration::from_millis(800)),
            None
        );
        assert_eq!(
            debouncer.should_emit_still(t1 + Duration::from_millis(749)),
            None
        );

        let t2 = t1 + Duration::from_millis(750);
        assert_eq!(debouncer.should_emit_still(t2), Some((1, 11)));
        assert_eq!(debouncer.should_emit_still(t2), None);
        assert_eq!(
            debouncer.should_emit_still(t2 + Duration::from_secs(5)),
            None
        );

        // After surviving >= 3.0s undisturbed, new motion keeps base 750ms threshold.
        let t3 = t2 + Duration::from_secs(4);
        debouncer.on_motion_frame(1, 12, t3);
        assert_eq!(debouncer.thrash_streak(), 0);
        assert_eq!(
            debouncer.should_emit_still(t3 + Duration::from_millis(750)),
            Some((1, 12))
        );
        assert_eq!(
            debouncer.should_emit_still(t3 + Duration::from_millis(1_500)),
            None
        );

        debouncer.reset();
        assert_eq!(debouncer.thrash_streak(), 0);
        assert_eq!(
            debouncer.should_emit_still(t3 + Duration::from_secs(2)),
            None
        );
        let t4 = t3 + Duration::from_secs(2);
        debouncer.on_motion_frame(1, 1, t4);
        assert_eq!(
            debouncer.should_emit_still(t4 + Duration::from_millis(750)),
            Some((1, 1))
        );
    }

    #[test]
    fn still_frame_debouncer_suppresses_530ms_blinking_cursor_and_backs_off_1hz_thrashing() {
        let t0 = Instant::now();
        let mut debouncer = StillFrameDebouncer::new();

        // 1. Windows 530ms caret blink (and 500ms IDE/terminal cursor) MUST emit ZERO stills!
        for tick in 0u64..12 {
            let now = t0 + Duration::from_millis(tick * 530);
            debouncer.on_motion_frame(1, (tick + 1) as u32, now);
            assert_eq!(
                debouncer.should_emit_still(now + Duration::from_millis(529)),
                None,
                "530ms cursor blink must never emit a still overlay"
            );
        }

        // 2. 1 Hz clock/spinner interrupts stills within < 1.5s -> adaptive thrash backoff
        //    escalates 750ms -> 1500ms -> 2500ms so sustained 1 Hz ticks emit ZERO further stills!
        debouncer.reset();
        let base = t0 + Duration::from_secs(10);

        // Tick 0 -> emits still #1 at +750ms; Tick 1 at +1000ms interrupts it after 250ms (< 1.5s) -> streak = 1 (still 750ms).
        debouncer.on_motion_frame(2, 1, base);
        assert_eq!(
            debouncer.should_emit_still(base + Duration::from_millis(750)),
            Some((2, 1))
        );
        let tick1 = base + Duration::from_millis(1_000);
        debouncer.on_motion_frame(2, 2, tick1);
        assert_eq!(debouncer.thrash_streak(), 1);
        assert_eq!(debouncer.effective_idle_delay(), Duration::from_millis(750));

        // Still #2 emitted at tick1 + 750ms; Tick 2 at tick1 + 1000ms interrupts -> streak = 2 -> backoff 1500ms!
        assert_eq!(
            debouncer.should_emit_still(tick1 + Duration::from_millis(750)),
            Some((2, 2))
        );
        let tick2 = tick1 + Duration::from_millis(1_000);
        debouncer.on_motion_frame(2, 3, tick2);
        assert_eq!(debouncer.thrash_streak(), 2);
        assert_eq!(
            debouncer.effective_idle_delay(),
            Duration::from_millis(1_500)
        );

        // Subsequent 1 Hz ticks (1000ms apart < 1500ms backoff) produce ZERO stills!
        for k in 0u64..5 {
            let tick_at = tick2 + Duration::from_millis(k * 1_000);
            debouncer.on_motion_frame(2, (3 + k) as u32, tick_at);
            assert_eq!(
                debouncer.should_emit_still(tick_at + Duration::from_millis(999)),
                None,
                "1 Hz tick during 1500ms backoff must not emit still"
            );
        }

        // A slower 2.0s pulse (1500ms still interrupted at 2000ms -> 500ms < 1.5s) escalates to 2500ms max!
        let slow0 = tick2 + Duration::from_secs(6);
        debouncer.on_motion_frame(2, 20, slow0);
        assert_eq!(
            debouncer.should_emit_still(slow0 + Duration::from_millis(1_499)),
            None
        );
        assert_eq!(
            debouncer.should_emit_still(slow0 + Duration::from_millis(1_500)),
            Some((2, 20))
        );
        let slow1 = slow0 + Duration::from_millis(2_000);
        debouncer.on_motion_frame(2, 21, slow1);
        assert_eq!(debouncer.thrash_streak(), 3);
        assert_eq!(
            debouncer.effective_idle_delay(),
            Duration::from_millis(2_500)
        );
        assert_eq!(
            debouncer.should_emit_still(slow1 + Duration::from_millis(2_499)),
            None
        );
        let still_quiet = slow1 + Duration::from_millis(2_500);
        assert_eq!(debouncer.should_emit_still(still_quiet), Some((2, 21)));

        // 3. Recovery: once that still survives >= 3.0s undisturbed, next motion resets streak -> 0 (750ms)!
        let recovered_motion = still_quiet + Duration::from_secs(3);
        debouncer.on_motion_frame(2, 22, recovered_motion);
        assert_eq!(debouncer.thrash_streak(), 0);
        assert_eq!(debouncer.effective_idle_delay(), Duration::from_millis(750));
        assert_eq!(
            debouncer.should_emit_still(recovered_motion + Duration::from_millis(750)),
            Some((2, 22))
        );
    }

    #[test]
    fn still_worker_encodes_off_thread_recycles_buffer_and_only_marks_on_submit() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        let mut worker = StillFrameWorker::spawn(tx);

        let mut debouncer = StillFrameDebouncer::with_delay(Duration::from_millis(10));
        let t0 = Instant::now();
        debouncer.on_motion_frame(2, 9, t0);
        assert_eq!(
            debouncer.peek_due_still(t0 + Duration::from_millis(5)),
            None
        );
        let (gop, frame) = debouncer
            .peek_due_still(t0 + Duration::from_millis(10))
            .expect("due");
        assert_eq!((gop, frame), (2, 9));
        assert_eq!(
            debouncer.peek_due_still(t0 + Duration::from_millis(10)),
            Some((2, 9))
        );

        let mut buf = worker.acquire_buffer();
        buf.resize(8 * 4 * 4, 200);
        worker
            .try_submit(StillEncodeJob {
                gop_id: gop,
                frame_id: frame,
                width: 8,
                height: 4,
                stride: 32,
                max_long_edge: STILL_MAX_LONG_EDGE,
                is_wan: false,
                bgra: buf,
            })
            .expect("queued");
        debouncer.mark_emitted(gop, frame);
        assert_eq!(
            debouncer.peek_due_still(t0 + Duration::from_millis(50)),
            None
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        let still = loop {
            if let Ok(s) = rx.try_recv() {
                break s;
            }
            assert!(Instant::now() < deadline, "still worker timed out");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(still.header.gop_id, 2);
        assert_eq!(still.header.frame_id, 9);
        assert_eq!((still.header.width, still.header.height), (8, 4));
        assert_eq!(&still.payload[..8], &PNG_SIGNATURE);

        let pool_deadline = Instant::now() + Duration::from_secs(1);
        while worker.is_busy() && Instant::now() < pool_deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        let recycled = worker.acquire_buffer();
        assert!(recycled.capacity() >= 8 * 4 * 4);

        worker.stop();
    }

    #[test]
    fn build_lock_screen_still_frame_caps_4k_to_1080p_jpeg_and_falls_back_to_png() {
        let src_w = 3840u32;
        let src_h = 2160u32;
        let stride = (src_w as usize) * 4;
        let bgra = vec![0x42u8; stride * (src_h as usize)];

        // 1. Valid JPEG encoder output -> 1920x1080 StillFormat::Jpeg (never 2560px/4K PNG).
        let mut seen_dims = (0u32, 0u32);
        let fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xFF, 0xD9];
        let jpeg_still = build_lock_screen_still_frame_with(
            3,
            7,
            &bgra,
            src_w,
            src_h,
            stride,
            STILL_MAX_LONG_EDGE, // intentionally pass 2560 to verify 1920 hard cap
            LOCK_STILL_JPEG_QUALITY,
            |_buf, w, h, _stride, _q| {
                seen_dims = (w, h);
                Ok(fake_jpeg.clone())
            },
        )
        .expect("build JPEG lock still");
        assert_eq!(seen_dims, (1920, 1080));
        assert_eq!(jpeg_still.header.width, 1920);
        assert_eq!(jpeg_still.header.height, 1080);
        assert_eq!(jpeg_still.header.format, StillFormat::Jpeg);
        assert_eq!(jpeg_still.payload.as_ref(), fake_jpeg.as_slice());

        // 2. WIC JPEG failure or malformed bytes -> falls back cleanly to opaque 1080p PNG.
        let png_still = build_lock_screen_still_frame_with(
            3,
            8,
            &bgra,
            src_w,
            src_h,
            stride,
            LOCK_STILL_MAX_LONG_EDGE,
            LOCK_STILL_JPEG_QUALITY,
            |_buf, _w, _h, _stride, _q| anyhow::bail!("simulated WIC unavailable"),
        )
        .expect("build PNG fallback lock still");
        assert_eq!(png_still.header.width, 1920);
        assert_eq!(png_still.header.height, 1080);
        assert_eq!(png_still.header.format, StillFormat::Png);
        assert_eq!(&png_still.payload[..8], &PNG_SIGNATURE);
    }

    #[test]
    fn build_on_demand_snapshot_honors_jpeg_webp_and_png_with_fallback() {
        let src_w = 2560u32;
        let src_h = 1440u32;
        let stride = (src_w as usize) * 4;
        let bgra = vec![0x7Au8; stride * (src_h as usize)];
        let fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0xFF, 0xD9];

        // 1. StillFormat::Jpeg encodes via JPEG encoder at 0.82 quality and returns Jpeg header.
        let mut seen_dims = (0u32, 0u32);
        let mut seen_q = 0.0f32;
        let jpeg_snap = build_on_demand_snapshot_with(
            vela_protocol::SNAPSHOT_GOP_ID,
            41,
            &bgra,
            src_w,
            src_h,
            stride,
            1280,
            StillFormat::Jpeg,
            ON_DEMAND_SNAPSHOT_JPEG_QUALITY,
            |_buf, w, h, _stride, q| {
                seen_dims = (w, h);
                seen_q = q;
                Ok(fake_jpeg.clone())
            },
        )
        .expect("jpeg snapshot");
        assert_eq!(seen_dims, (1280, 720));
        assert!((seen_q - 0.82).abs() < 1e-6);
        assert_eq!(jpeg_snap.header.format, StillFormat::Jpeg);
        assert_eq!(
            (jpeg_snap.header.width, jpeg_snap.header.height),
            (1280, 720)
        );
        assert!(png_util::is_valid_jpeg_bytes(&jpeg_snap.payload));

        // 2. StillFormat::WebP falls back to StillFormat::Jpeg on Windows.
        let webp_snap = build_on_demand_snapshot_with(
            vela_protocol::SNAPSHOT_GOP_ID,
            42,
            &bgra,
            src_w,
            src_h,
            stride,
            1280,
            StillFormat::WebP,
            ON_DEMAND_SNAPSHOT_JPEG_QUALITY,
            |_buf, _w, _h, _stride, _q| Ok(fake_jpeg.clone()),
        )
        .expect("webp->jpeg snapshot");
        assert_eq!(webp_snap.header.format, StillFormat::Jpeg);
        assert!(png_util::is_valid_jpeg_bytes(&webp_snap.payload));

        // 3. StillFormat::Png honors lossless PNG without invoking JPEG encoder.
        let mut jpeg_called = false;
        let png_snap = build_on_demand_snapshot_with(
            vela_protocol::SNAPSHOT_GOP_ID,
            43,
            &bgra,
            src_w,
            src_h,
            stride,
            1280,
            StillFormat::Png,
            ON_DEMAND_SNAPSHOT_JPEG_QUALITY,
            |_buf, _w, _h, _stride, _q| {
                jpeg_called = true;
                Ok(fake_jpeg.clone())
            },
        )
        .expect("png snapshot");
        assert!(!jpeg_called);
        assert_eq!(png_snap.header.format, StillFormat::Png);
        assert_eq!((png_snap.header.width, png_snap.header.height), (1280, 720));
        assert_eq!(&png_snap.payload[..8], &PNG_SIGNATURE);

        // 4. WIC JPEG failure falls back cleanly to StillFormat::Png.
        let fallback_snap = build_on_demand_snapshot_with(
            vela_protocol::SNAPSHOT_GOP_ID,
            44,
            &bgra,
            src_w,
            src_h,
            stride,
            1280,
            StillFormat::Jpeg,
            ON_DEMAND_SNAPSHOT_JPEG_QUALITY,
            |_buf, _w, _h, _stride, _q| anyhow::bail!("simulated WIC JPEG failure"),
        )
        .expect("jpeg->png fallback snapshot");
        assert_eq!(fallback_snap.header.format, StillFormat::Png);
        assert_eq!(&fallback_snap.payload[..8], &PNG_SIGNATURE);
    }
}
