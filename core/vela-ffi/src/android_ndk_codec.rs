#![cfg_attr(not(target_os = "android"), allow(dead_code))]
//! Zero-GC Android NDK `AMediaCodec` hardware video decoder (`libmediandk.so` + `libandroid.so`).
//!
//! Dynamically loaded via `dlopen` / `dlsym` (zero extra Rust crate dependencies) so incoming
//! QUIC video payloads copy straight into native `AMediaCodec_getInputBuffer` memory and render
//! directly to `ANativeWindow` without ever allocating a JVM `byte[]` or triggering ART GC.
//!
//! v0.5 upgrades:
//! - Dedicated native feeder thread (`vela-ndk-feeder`) with bounded latest-IDR queue so Tokio
//!   media workers and Android UI surface callbacks NEVER block on `dequeueInputBuffer` or HAL `configure`.
//! - Disposable-frame gap skipping (zero IDR storm when a disposable frame is dropped on wire or queue).
//! - Lock-free `NdkTelemetry` atomics (`decoded_frames`, `latest_gop_id`, `latest_frame_id`,
//!   `first_frame_rendered`, `active_width`, `active_height`, `fallback_triggered`).
//! - Honors negotiated `target_fps`, `is_ten_bit` (HEVC Main10), `color_range` (full/limited/auto),
//!   `color_standard`, and `color_transfer` in `AMediaFormat`.
//! - Resets `consecutive_faults = 0` ONLY after the drain thread produces a real decoded output buffer.

use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use vela_protocol::{VideoCodec, VideoFrameHeader};

use crate::CallbackBarrier;

/// Minimum input buffer size requested from `AMediaCodec` (2 MiB) so large complex desktop IDRs
/// never exceed the codec's default input buffer capacity and trigger keyframe loops.
pub(crate) const MIN_NDK_MAX_INPUT_BYTES: usize = 2 * 1024 * 1024;

/// Maximum pending encoded frames buffered in the native feeder queue before evicting stale/disposable frames.
pub(crate) const MAX_FEEDER_QUEUE_FRAMES: usize = 8;

/// Android `MediaFormat` / `AMediaFormat` color-range constants.
pub(crate) const COLOR_RANGE_AUTO: i32 = 0;
pub(crate) const COLOR_RANGE_FULL: i32 = 1;
pub(crate) const COLOR_RANGE_LIMITED: i32 = 2;

/// Android `MediaFormat` / `AMediaFormat` color-standard constants.
pub(crate) const COLOR_STANDARD_BT709: i32 = 1;
pub(crate) const COLOR_STANDARD_BT601_PAL: i32 = 2;
pub(crate) const COLOR_STANDARD_BT601_NTSC: i32 = 4;
pub(crate) const COLOR_STANDARD_BT2020: i32 = 6;

/// Android `MediaFormat` / `AMediaFormat` color-transfer constants.
pub(crate) const COLOR_TRANSFER_LINEAR: i32 = 1;
pub(crate) const COLOR_TRANSFER_SDR_VIDEO: i32 = 3;
pub(crate) const COLOR_TRANSFER_ST2084: i32 = 6;
pub(crate) const COLOR_TRANSFER_HLG: i32 = 7;

/// Android `MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10`.
pub(crate) const HEVC_PROFILE_MAIN10: i32 = 2;

/// Negotiated decoder tuning parameters applied to `AMediaFormat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NdkVideoConfig {
    pub target_fps: u8,
    pub color_range: i32,
    pub color_standard: i32,
    pub color_transfer: i32,
}

impl Default for NdkVideoConfig {
    fn default() -> Self {
        Self {
            target_fps: 60,
            color_range: COLOR_RANGE_AUTO,
            color_standard: COLOR_STANDARD_BT709,
            color_transfer: COLOR_TRANSFER_SDR_VIDEO,
        }
    }
}

impl NdkVideoConfig {
    pub(crate) fn sanitized(
        target_fps: u8,
        color_range: i32,
        color_standard: i32,
        color_transfer: i32,
    ) -> Self {
        let fps = target_fps.clamp(30, 120);
        let range = match color_range {
            COLOR_RANGE_AUTO | COLOR_RANGE_FULL | COLOR_RANGE_LIMITED => color_range,
            _ => COLOR_RANGE_AUTO,
        };
        let standard = match color_standard {
            COLOR_STANDARD_BT709
            | COLOR_STANDARD_BT601_PAL
            | COLOR_STANDARD_BT601_NTSC
            | COLOR_STANDARD_BT2020 => color_standard,
            _ => COLOR_STANDARD_BT709,
        };
        let transfer = match color_transfer {
            COLOR_TRANSFER_LINEAR
            | COLOR_TRANSFER_SDR_VIDEO
            | COLOR_TRANSFER_ST2084
            | COLOR_TRANSFER_HLG => color_transfer,
            _ => COLOR_TRANSFER_SDR_VIDEO,
        };
        Self {
            target_fps: fps,
            color_range: range,
            color_standard: standard,
            color_transfer: transfer,
        }
    }
}

/// Configuration fingerprint for an active `AMediaCodec` instance; any change (resolution, codec,
/// 10-bit/4:4:4 profile, negotiated FPS, or color metadata) triggers a clean codec reconfigure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DecoderConfigKey {
    pub codec: VideoCodec,
    pub width: u16,
    pub height: u16,
    pub is_ten_bit: bool,
    pub is_chroma_444: bool,
    pub target_fps: u8,
    pub color_range: i32,
    pub color_standard: i32,
    pub color_transfer: i32,
}

impl DecoderConfigKey {
    #[cfg(test)]
    pub(crate) fn from_header(header: VideoFrameHeader) -> Self {
        Self::from_header_and_config(header, NdkVideoConfig::default())
    }

    pub(crate) fn from_header_and_config(header: VideoFrameHeader, cfg: NdkVideoConfig) -> Self {
        Self {
            codec: header.codec,
            width: header.width,
            height: header.height,
            is_ten_bit: header.is_ten_bit(),
            is_chroma_444: header.is_chroma_444(),
            target_fps: cfg.target_fps.clamp(30, 120),
            color_range: cfg.color_range,
            color_standard: cfg.color_standard,
            color_transfer: cfg.color_transfer,
        }
    }

    /// True when the active `AMediaCodec` can keep decoding without teardown/reconfigure.
    /// Deliberately excludes `target_fps` so dynamic refresh/thermal hint updates (`60 <-> 120`)
    /// never cause a 100-300ms hardware codec rebuild freeze when bitstream geometry is unchanged.
    pub(crate) fn matches_active_codec(&self, other: &Self) -> bool {
        self.codec == other.codec
            && self.width == other.width
            && self.height == other.height
            && self.is_ten_bit == other.is_ten_bit
            && self.is_chroma_444 == other.is_chroma_444
            && self.color_range == other.color_range
            && self.color_standard == other.color_standard
            && self.color_transfer == other.color_transfer
    }
}

/// Pure resolved `AMediaFormat` parameters derived from `DecoderConfigKey` (cross-platform testable).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NdkFormatSpec {
    pub width: i32,
    pub height: i32,
    pub max_input_size: i32,
    pub frame_rate: i32,
    pub operating_rate: i32,
    pub hevc_profile: Option<i32>,
    pub color_range: Option<i32>,
    pub color_standard: i32,
    pub color_transfer: i32,
}

impl NdkFormatSpec {
    pub(crate) fn from_key(cfg: DecoderConfigKey) -> Self {
        let fps = cfg.target_fps.clamp(30, 120) as i32;
        let hevc_profile = if cfg.is_ten_bit && cfg.codec == VideoCodec::Hevc {
            Some(HEVC_PROFILE_MAIN10)
        } else {
            None
        };
        let color_range = match cfg.color_range {
            COLOR_RANGE_FULL | COLOR_RANGE_LIMITED => Some(cfg.color_range),
            _ => None, // AUTO -> let HAL follow Annex-B SPS VUI video_full_range_flag
        };
        Self {
            width: cfg.width as i32,
            height: cfg.height as i32,
            max_input_size: compute_max_input_size(cfg.width, cfg.height),
            frame_rate: fps,
            operating_rate: fps,
            hevc_profile,
            color_range,
            color_standard: cfg.color_standard,
            color_transfer: cfg.color_transfer,
        }
    }
}

/// Computes `KEY_MAX_INPUT_SIZE` (`"max-input-size"`) for `AMediaFormat`: at least
/// `max(width * height, 2 MiB)`, clamped to `i32::MAX`.
pub(crate) fn compute_max_input_size(width: u16, height: u16) -> i32 {
    let pixels = (width as usize).saturating_mul(height as usize);
    pixels.max(MIN_NDK_MAX_INPUT_BYTES).min(i32::MAX as usize) as i32
}

/// Lock-free atomic telemetry exposed to Android (`liveFps`, `hasFirstFrame`, `BitmapOverlay`
/// 250ms idle trigger, and `PixelCopy` thumbnails) while NDK zero-GC decoding is active.
#[derive(Default)]
pub(crate) struct NdkTelemetry {
    pub decoded_frames: AtomicU64,
    pub latest_gop_id: AtomicU32,
    pub latest_frame_id: AtomicU32,
    pub first_frame_rendered: AtomicBool,
    pub active_width: AtomicU32,
    pub active_height: AtomicU32,
    pub fallback_triggered: AtomicBool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NdkTelemetrySnapshot {
    pub decoded_frames: u64,
    pub latest_gop_id: u32,
    pub latest_frame_id: u32,
    pub first_frame_rendered: bool,
    pub active_width: u32,
    pub active_height: u32,
    pub fallback_triggered: bool,
}

impl NdkTelemetry {
    pub(crate) fn reset_for_attach(&self) {
        self.decoded_frames.store(0, Ordering::Release);
        self.latest_gop_id.store(0, Ordering::Release);
        self.latest_frame_id.store(0, Ordering::Release);
        self.first_frame_rendered.store(false, Ordering::Release);
        self.active_width.store(0, Ordering::Release);
        self.active_height.store(0, Ordering::Release);
        self.fallback_triggered.store(false, Ordering::Release);
    }

    pub(crate) fn record_submitted(&self, header: VideoFrameHeader) {
        self.latest_gop_id.store(header.gop_id, Ordering::Release);
        self.latest_frame_id
            .store(header.frame_id, Ordering::Release);
        self.active_width
            .store(header.width as u32, Ordering::Release);
        self.active_height
            .store(header.height as u32, Ordering::Release);
    }

    /// Records a real decoded output buffer released to SurfaceFlinger; returns `true` on the
    /// very first rendered frame transition (`false -> true`).
    pub(crate) fn record_output_rendered(&self) -> bool {
        self.decoded_frames.fetch_add(1, Ordering::AcqRel);
        !self.first_frame_rendered.swap(true, Ordering::AcqRel)
    }

    pub(crate) fn snapshot(&self) -> NdkTelemetrySnapshot {
        NdkTelemetrySnapshot {
            decoded_frames: self.decoded_frames.load(Ordering::Acquire),
            latest_gop_id: self.latest_gop_id.load(Ordering::Acquire),
            latest_frame_id: self.latest_frame_id.load(Ordering::Acquire),
            first_frame_rendered: self.first_frame_rendered.load(Ordering::Acquire),
            active_width: self.active_width.load(Ordering::Acquire),
            active_height: self.active_height.load(Ordering::Acquire),
            fallback_triggered: self.fallback_triggered.load(Ordering::Acquire),
        }
    }
}

/// Tracks hardware drain faults and ONLY resets `consecutive_faults = 0` AFTER a real decoded
/// output buffer has been produced by the drain loop (never merely upon `queueInputBuffer`).
#[derive(Debug, Default)]
pub(crate) struct FaultTracker {
    consecutive_faults: u8,
}

impl FaultTracker {
    pub(crate) fn on_output_produced(&mut self) {
        self.consecutive_faults = 0;
    }

    /// Records a fatal codec/drain fault. Returns `true` when threshold (`>= 2`) is reached
    /// and the decoder must fall back to Java `MediaCodec`.
    pub(crate) fn on_fault(&mut self) -> bool {
        self.consecutive_faults = self.consecutive_faults.saturating_add(1);
        self.consecutive_faults >= 2
    }

    #[cfg(test)]
    pub(crate) fn count(&self) -> u8 {
        self.consecutive_faults
    }
}

/// Checks whether a frame sequence transition `(prev_gop, prev_fid) -> header` is continuous,
/// allowing any confirmed disposable frame IDs in `(prev_fid + 1 .. header.frame_id)` to be
/// skipped cleanly without triggering an IDR storm.
pub(crate) fn is_frame_continuous_with_disposable_skips(
    last_submitted: Option<(u32, u32)>,
    header: VideoFrameHeader,
    skipped_disposable: &mut BTreeSet<(u32, u32)>,
) -> bool {
    let Some((prev_gop, prev_fid)) = last_submitted else {
        return false;
    };
    if header.gop_id != prev_gop {
        return false;
    }
    let delta = header.frame_id.wrapping_sub(prev_fid);
    if delta == 0 || delta > 64 {
        return false;
    }
    if delta == 1 {
        return true;
    }
    // Every skipped frame strictly between prev_fid and header.frame_id must be a confirmed disposable drop.
    for step in 1..delta {
        let missing = prev_fid.wrapping_add(step);
        if !skipped_disposable.contains(&(prev_gop, missing)) {
            return false;
        }
    }
    for step in 1..delta {
        let missing = prev_fid.wrapping_add(step);
        skipped_disposable.remove(&(prev_gop, missing));
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QueuePushOutcome {
    Enqueued,
    DroppedDisposable,
    DroppedNeedsKeyframe,
    Closed,
}

/// Bounded latest-IDR queue decoupling Tokio QUIC media workers from blocking `AMediaCodec` HAL calls.
pub(crate) struct FeederQueue {
    frames: VecDeque<(VideoFrameHeader, Bytes)>,
    skipped_disposable: BTreeSet<(u32, u32)>,
    config: NdkVideoConfig,
    closed: bool,
    last_keyframe_req: Option<Instant>,
}

impl FeederQueue {
    pub(crate) fn new(config: NdkVideoConfig) -> Self {
        Self {
            frames: VecDeque::with_capacity(MAX_FEEDER_QUEUE_FRAMES),
            skipped_disposable: BTreeSet::new(),
            config,
            closed: false,
            last_keyframe_req: None,
        }
    }

    pub(crate) fn set_config(&mut self, config: NdkVideoConfig) {
        self.config = config;
    }

    pub(crate) fn config(&self) -> NdkVideoConfig {
        self.config
    }

    pub(crate) fn record_skipped_disposable(&mut self, gop_id: u32, frame_id: u32) {
        if self.skipped_disposable.len() > 128 {
            self.skipped_disposable.pop_first();
        }
        self.skipped_disposable.insert((gop_id, frame_id));
    }

    pub(crate) fn drain_skipped_disposable_into(&mut self, dst: &mut BTreeSet<(u32, u32)>) {
        while let Some(id) = self.skipped_disposable.pop_first() {
            dst.insert(id);
        }
    }

    pub(crate) fn push_frame(
        &mut self,
        header: VideoFrameHeader,
        payload: Bytes,
    ) -> QueuePushOutcome {
        if self.closed {
            return QueuePushOutcome::Closed;
        }
        if header.is_keyframe() {
            // Latest-IDR semantics: flush obsolete older-GOP / stale backlog so fresh IDR renders immediately.
            self.frames
                .retain(|(h, _)| h.gop_id == header.gop_id && h.frame_id > header.frame_id);
            while self.frames.len() >= MAX_FEEDER_QUEUE_FRAMES {
                self.frames.pop_back();
            }
            self.frames.push_front((header, payload));
            return QueuePushOutcome::Enqueued;
        }

        if self.frames.len() >= MAX_FEEDER_QUEUE_FRAMES {
            if header.is_disposable() {
                self.record_skipped_disposable(header.gop_id, header.frame_id);
                return QueuePushOutcome::DroppedDisposable;
            }
            // Prefer evicting an already-queued disposable frame over dropping a reference P-frame.
            if let Some(pos) = self.frames.iter().position(|(h, _)| h.is_disposable())
                && let Some((evicted, _)) = self.frames.remove(pos)
            {
                self.record_skipped_disposable(evicted.gop_id, evicted.frame_id);
                self.frames.push_back((header, payload));
                return QueuePushOutcome::Enqueued;
            }
            return QueuePushOutcome::DroppedNeedsKeyframe;
        }

        self.frames.push_back((header, payload));
        QueuePushOutcome::Enqueued
    }

    pub(crate) fn pop_next(&mut self) -> Option<(VideoFrameHeader, Bytes)> {
        self.frames.pop_front()
    }

    pub(crate) fn should_request_keyframe_now(&mut self, now: Instant) -> bool {
        let should = match self.last_keyframe_req {
            None => true,
            Some(prev) => now.duration_since(prev) >= Duration::from_millis(250),
        };
        if should {
            self.last_keyframe_req = Some(now);
        }
        should
    }

    pub(crate) fn close(&mut self) {
        self.closed = true;
        self.frames.clear();
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.frames.len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SubmitOutcome {
    /// Frame was enqueued to the dedicated native feeder thread (non-blocking).
    Submitted,
    /// Queue dropped a reference frame or decoder awaits an IDR; caller should request a keyframe.
    NeedsKeyframe,
    /// Disposable frame or throttled frame dropped while awaiting IDR.
    DroppedAwaitingKeyframe,
    /// NDK codec permanently faulted; caller should detach and fall back to Kotlin MediaCodec.
    FallbackToJava,
}

/// Joins the thread handle stored in `slot` while holding the mutex (so concurrent callers wait
/// until teardown completes), skipping the join without losing the handle if invoked from the
/// target thread itself.
pub(crate) fn join_thread_if_not_self(slot: &Mutex<Option<std::thread::JoinHandle<()>>>) {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    let can_join = guard
        .as_ref()
        .is_some_and(|jh| jh.thread().id() != std::thread::current().id());
    if can_join && let Some(jh) = guard.take() {
        let _ = jh.join();
    }
}

/// Abstract surface-bound hardware decoder interface implemented by `NdkVideoDecoder` on Android
/// and exercised directly in host concurrency tests via `NdkDecoderSlot`.
pub(crate) trait ManagedVideoDecoder: Send + Sync + 'static {
    fn set_config(&self, cfg: NdkVideoConfig);
    fn record_skipped_disposable(&self, ids: &[(u32, u32)]);
    fn submit_frame(&self, header: VideoFrameHeader, payload: Bytes) -> SubmitOutcome;
    fn request_shutdown(&self);
    fn shutdown_and_join(&self);
}

/// Serializes `nativeAttachVideoSurface`, `nativeDetachVideoSurface`, and `nativeDisconnect`
/// NDK teardown via `surface_op_lock` (NEVER acquired on the Tokio media reader hot path) while
/// allowing `FallbackToJava` to run `shutdown_and_join()` on Tokio's blocking pool before Java
/// frame fallback without racing concurrent surface attach/detach/disconnect transitions.
pub(crate) struct NdkDecoderSlot<D: ManagedVideoDecoder> {
    surface_op_lock: Mutex<()>,
    attach_in_progress: AtomicBool,
    decoder: Mutex<Option<Arc<D>>>,
}

impl<D: ManagedVideoDecoder> Default for NdkDecoderSlot<D> {
    fn default() -> Self {
        Self::new()
    }
}

struct ResetBoolOnDrop<'a>(&'a AtomicBool);

impl Drop for ResetBoolOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl<D: ManagedVideoDecoder> NdkDecoderSlot<D> {
    pub(crate) fn new() -> Self {
        Self {
            surface_op_lock: Mutex::new(()),
            attach_in_progress: AtomicBool::new(false),
            decoder: Mutex::new(None),
        }
    }

    pub(crate) fn set_config(&self, cfg: NdkVideoConfig) {
        let dec = self
            .decoder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(dec) = dec {
            dec.set_config(cfg);
        }
    }

    /// Serializes surface attach against concurrent detach/attach/disconnect transitions.
    /// Re-checks `barrier.is_stopped()` both before creating and before storing the new decoder
    /// so a late attach racing disconnect can never install a stale decoder / `ANativeWindow`.
    pub(crate) fn attach_with<F>(&self, barrier: &CallbackBarrier, build: F) -> bool
    where
        F: FnOnce() -> Option<D>,
    {
        let _surface_op = self
            .surface_op_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if barrier.is_stopped() {
            return false;
        }
        self.attach_in_progress.store(true, Ordering::Release);
        let _reset_attaching = ResetBoolOnDrop(&self.attach_in_progress);
        let prev = self
            .decoder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(old) = prev {
            old.shutdown_and_join();
        }
        let Some(dec) = build() else {
            return false;
        };
        if barrier.is_stopped() {
            dec.shutdown_and_join();
            return false;
        }
        let replaced = self
            .decoder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(Arc::new(dec));
        if let Some(old) = replaced {
            old.shutdown_and_join();
        }
        true
    }

    /// Serializes surface detach / disconnect NDK teardown and synchronously joins the feeder
    /// thread so `AMediaCodec_stop`/`delete` and `ANativeWindow_release` complete before return.
    pub(crate) fn detach_and_join(&self) {
        let _surface_op = self
            .surface_op_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev = self
            .decoder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(old) = prev {
            old.shutdown_and_join();
        }
    }

    /// Hot-path video submission for the Tokio media reader (NEVER locks `surface_op_lock`).
    /// On `SubmitOutcome::FallbackToJava`, releases `self.decoder`, awaits
    /// `tokio::task::spawn_blocking(move || dec.shutdown_and_join())`, and clears the failed
    /// decoder BEFORE returning `FallbackToJava` so Java `MediaCodec.configure(surface)` never
    /// races the old `ANativeWindow` producer (`-EBUSY`).
    pub(crate) async fn submit_frame_or_fallback(
        &self,
        skipped: &[(u32, u32)],
        header: VideoFrameHeader,
        payload: &Bytes,
    ) -> Option<SubmitOutcome> {
        for attempt in 0..2 {
            let dec = self
                .decoder
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()?;
            if attempt == 0 && !skipped.is_empty() {
                dec.record_skipped_disposable(skipped);
            }
            let res = dec.submit_frame(header, payload.clone());
            if res != SubmitOutcome::FallbackToJava {
                return Some(res);
            }

            dec.request_shutdown();
            let dec_for_join = dec.clone();
            let _ = tokio::task::spawn_blocking(move || {
                dec_for_join.shutdown_and_join();
            })
            .await;

            let (replaced_with_fresh, attaching_now) = {
                let mut guard = self.decoder.lock().unwrap_or_else(|e| e.into_inner());
                if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &dec)) {
                    *guard = None;
                    (false, false)
                } else {
                    (
                        guard.is_some(),
                        self.attach_in_progress.load(Ordering::Acquire),
                    )
                }
            };
            if replaced_with_fresh {
                continue;
            }
            if attaching_now {
                // A concurrent `attach_with` already took ownership of the old decoder and is
                // mid-transition installing a fresh Surface decoder; request a keyframe instead
                // of emitting a spurious Java fallback frame that would tear down the new Surface.
                return Some(SubmitOutcome::NeedsKeyframe);
            }
            return Some(SubmitOutcome::FallbackToJava);
        }
        Some(SubmitOutcome::FallbackToJava)
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.decoder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
    }
}

#[cfg(target_os = "android")]
mod imp {
    use std::collections::BTreeSet;
    use std::ffi::{c_char, c_int, c_long, c_void};
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use bytes::Bytes;
    use vela_protocol::{VideoCodec, VideoFrameHeader};

    use super::{
        DecoderConfigKey, FaultTracker, FeederQueue, ManagedVideoDecoder, NdkFormatSpec,
        NdkTelemetry, NdkVideoConfig, QueuePushOutcome, SubmitOutcome,
        is_frame_continuous_with_disposable_skips, join_thread_if_not_self,
    };

    const RTLD_NOW: c_int = 2;
    const CLOCK_MONOTONIC: c_int = 1;
    const AMEDIA_OK: i32 = 0;
    const AMEDIACODEC_BUFFER_FLAG_KEY_FRAME: u32 = 1;
    const AMEDIACODEC_INFO_TRY_AGAIN_LATER: isize = -1;
    const AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED: isize = -2;
    const AMEDIACODEC_INFO_OUTPUT_BUFFERS_CHANGED: isize = -3;

    #[repr(C)]
    struct Timespec {
        tv_sec: c_long,
        tv_nsec: c_long,
    }

    #[repr(C)]
    struct ANativeWindow {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct AMediaCodec {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct AMediaFormat {
        _private: [u8; 0],
    }

    #[repr(C)]
    #[derive(Default)]
    struct AMediaCodecBufferInfo {
        offset: i32,
        size: i32,
        presentation_time_us: i64,
        flags: u32,
    }

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn clock_gettime(clk_id: c_int, tp: *mut Timespec) -> c_int;
    }

    fn now_monotonic_ns() -> i64 {
        let mut ts = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        #[allow(clippy::unnecessary_cast)]
        if unsafe { clock_gettime(CLOCK_MONOTONIC, &mut ts) } == 0 {
            (ts.tv_sec as i64)
                .saturating_mul(1_000_000_000)
                .saturating_add(ts.tv_nsec as i64)
        } else {
            0
        }
    }

    fn now_monotonic_us() -> u64 {
        let ns = now_monotonic_ns();
        if ns > 0 { (ns / 1_000) as u64 } else { 0 }
    }

    type FnNativeWindowFromSurface =
        unsafe extern "C" fn(env: *mut c_void, surface: *mut c_void) -> *mut ANativeWindow;
    type FnNativeWindowRelease = unsafe extern "C" fn(window: *mut ANativeWindow);

    type FnCodecCreateDecoderByType = unsafe extern "C" fn(mime: *const c_char) -> *mut AMediaCodec;
    type FnCodecConfigure = unsafe extern "C" fn(
        codec: *mut AMediaCodec,
        format: *const AMediaFormat,
        surface: *mut ANativeWindow,
        crypto: *mut c_void,
        flags: u32,
    ) -> i32;
    type FnCodecStart = unsafe extern "C" fn(codec: *mut AMediaCodec) -> i32;
    type FnCodecStop = unsafe extern "C" fn(codec: *mut AMediaCodec) -> i32;
    type FnCodecDelete = unsafe extern "C" fn(codec: *mut AMediaCodec) -> i32;
    type FnCodecDequeueInputBuffer =
        unsafe extern "C" fn(codec: *mut AMediaCodec, timeout_us: i64) -> isize;
    type FnCodecGetInputBuffer =
        unsafe extern "C" fn(codec: *mut AMediaCodec, idx: usize, out_size: *mut usize) -> *mut u8;
    type FnCodecQueueInputBuffer = unsafe extern "C" fn(
        codec: *mut AMediaCodec,
        idx: usize,
        offset: c_long,
        size: usize,
        time_us: u64,
        flags: u32,
    ) -> i32;
    type FnCodecDequeueOutputBuffer = unsafe extern "C" fn(
        codec: *mut AMediaCodec,
        info: *mut AMediaCodecBufferInfo,
        timeout_us: i64,
    ) -> isize;
    type FnCodecReleaseOutputBuffer =
        unsafe extern "C" fn(codec: *mut AMediaCodec, idx: usize, render: bool) -> i32;
    type FnCodecReleaseOutputBufferAtTime =
        unsafe extern "C" fn(codec: *mut AMediaCodec, idx: usize, timestamp_ns: i64) -> i32;

    type FnFormatNew = unsafe extern "C" fn() -> *mut AMediaFormat;
    type FnFormatDelete = unsafe extern "C" fn(format: *mut AMediaFormat) -> i32;
    type FnFormatSetString =
        unsafe extern "C" fn(format: *mut AMediaFormat, name: *const c_char, value: *const c_char);
    type FnFormatSetInt32 =
        unsafe extern "C" fn(format: *mut AMediaFormat, name: *const c_char, value: i32);

    #[derive(Clone, Copy)]
    struct NdkSymbols {
        window_from_surface: FnNativeWindowFromSurface,
        window_release: FnNativeWindowRelease,
        codec_create_decoder_by_type: FnCodecCreateDecoderByType,
        codec_configure: FnCodecConfigure,
        codec_start: FnCodecStart,
        codec_stop: FnCodecStop,
        codec_delete: FnCodecDelete,
        codec_dequeue_input_buffer: FnCodecDequeueInputBuffer,
        codec_get_input_buffer: FnCodecGetInputBuffer,
        codec_queue_input_buffer: FnCodecQueueInputBuffer,
        codec_dequeue_output_buffer: FnCodecDequeueOutputBuffer,
        codec_release_output_buffer: FnCodecReleaseOutputBuffer,
        codec_release_output_buffer_at_time: Option<FnCodecReleaseOutputBufferAtTime>,
        format_new: FnFormatNew,
        format_delete: FnFormatDelete,
        format_set_string: FnFormatSetString,
        format_set_int32: FnFormatSetInt32,
    }

    static NDK_SYMBOLS: OnceLock<Option<NdkSymbols>> = OnceLock::new();
    static NDK_DECODER_PROBED: OnceLock<bool> = OnceLock::new();

    unsafe fn load_sym<T>(handle: *mut c_void, name: &[u8]) -> Option<T> {
        let ptr = unsafe { dlsym(handle, name.as_ptr().cast::<c_char>()) };
        if ptr.is_null() {
            return None;
        }
        Some(unsafe { std::mem::transmute_copy(&ptr) })
    }

    impl NdkSymbols {
        fn get() -> Option<&'static Self> {
            NDK_SYMBOLS
                .get_or_init(|| unsafe {
                    let libandroid = dlopen(c"libandroid.so".as_ptr(), RTLD_NOW);
                    let libmediandk = dlopen(c"libmediandk.so".as_ptr(), RTLD_NOW);
                    if libandroid.is_null() || libmediandk.is_null() {
                        return None;
                    }
                    Some(Self {
                        window_from_surface: load_sym(libandroid, b"ANativeWindow_fromSurface\0")?,
                        window_release: load_sym(libandroid, b"ANativeWindow_release\0")?,
                        codec_create_decoder_by_type: load_sym(
                            libmediandk,
                            b"AMediaCodec_createDecoderByType\0",
                        )?,
                        codec_configure: load_sym(libmediandk, b"AMediaCodec_configure\0")?,
                        codec_start: load_sym(libmediandk, b"AMediaCodec_start\0")?,
                        codec_stop: load_sym(libmediandk, b"AMediaCodec_stop\0")?,
                        codec_delete: load_sym(libmediandk, b"AMediaCodec_delete\0")?,
                        codec_dequeue_input_buffer: load_sym(
                            libmediandk,
                            b"AMediaCodec_dequeueInputBuffer\0",
                        )?,
                        codec_get_input_buffer: load_sym(
                            libmediandk,
                            b"AMediaCodec_getInputBuffer\0",
                        )?,
                        codec_queue_input_buffer: load_sym(
                            libmediandk,
                            b"AMediaCodec_queueInputBuffer\0",
                        )?,
                        codec_dequeue_output_buffer: load_sym(
                            libmediandk,
                            b"AMediaCodec_dequeueOutputBuffer\0",
                        )?,
                        codec_release_output_buffer: load_sym(
                            libmediandk,
                            b"AMediaCodec_releaseOutputBuffer\0",
                        )?,
                        codec_release_output_buffer_at_time: load_sym(
                            libmediandk,
                            b"AMediaCodec_releaseOutputBufferAtTime\0",
                        ),
                        format_new: load_sym(libmediandk, b"AMediaFormat_new\0")?,
                        format_delete: load_sym(libmediandk, b"AMediaFormat_delete\0")?,
                        format_set_string: load_sym(libmediandk, b"AMediaFormat_setString\0")?,
                        format_set_int32: load_sym(libmediandk, b"AMediaFormat_setInt32\0")?,
                    })
                })
                .as_ref()
        }

        fn has_hardware_decoder(&self) -> bool {
            *NDK_DECODER_PROBED.get_or_init(|| unsafe {
                let probe = (self.codec_create_decoder_by_type)(c"video/hevc".as_ptr());
                if !probe.is_null() {
                    let _ = (self.codec_delete)(probe);
                    return true;
                }
                let probe_avc = (self.codec_create_decoder_by_type)(c"video/avc".as_ptr());
                if !probe_avc.is_null() {
                    let _ = (self.codec_delete)(probe_avc);
                    return true;
                }
                false
            })
        }
    }

    pub struct NdkCallbacks {
        pub on_needs_keyframe: Arc<dyn Fn() + Send + Sync>,
        pub on_first_frame: Arc<dyn Fn(u32, u32) + Send + Sync>,
    }

    struct ActiveCodec {
        syms: &'static NdkSymbols,
        codec: *mut AMediaCodec,
        config: DecoderConfigKey,
        drain_stop: Arc<AtomicBool>,
        drain_faulted: Arc<AtomicBool>,
        output_produced: Arc<AtomicBool>,
        drain_thread: Option<JoinHandle<()>>,
    }

    impl Drop for ActiveCodec {
        fn drop(&mut self) {
            self.drain_stop.store(true, Ordering::Release);
            if let Some(handle) = self.drain_thread.take()
                && handle.thread().id() != std::thread::current().id()
            {
                let _ = handle.join();
            }
            if !self.codec.is_null() {
                unsafe {
                    let _ = (self.syms.codec_stop)(self.codec);
                    let _ = (self.syms.codec_delete)(self.codec);
                }
                self.codec = ptr::null_mut();
            }
        }
    }

    struct FeederWorker {
        syms: &'static NdkSymbols,
        window: *mut ANativeWindow,
        telemetry: Arc<NdkTelemetry>,
        callbacks: NdkCallbacks,
        active: Option<ActiveCodec>,
        last_submitted: Option<(u32, u32)>,
        skipped_disposable: BTreeSet<(u32, u32)>,
        awaiting_keyframe: bool,
        last_keyframe_req: Option<Instant>,
        faults: FaultTracker,
    }

    impl FeederWorker {
        fn request_keyframe_throttled(&mut self) {
            let now = Instant::now();
            let should = match self.last_keyframe_req {
                None => true,
                Some(prev) => now.duration_since(prev) >= Duration::from_millis(250),
            };
            if should {
                self.last_keyframe_req = Some(now);
                (self.callbacks.on_needs_keyframe)();
            }
        }

        fn configure_codec(&mut self, cfg: DecoderConfigKey) -> bool {
            self.active = None;

            let mime = match cfg.codec {
                VideoCodec::Hevc => c"video/hevc",
                VideoCodec::H264 => c"video/avc",
            };

            let codec = unsafe { (self.syms.codec_create_decoder_by_type)(mime.as_ptr()) };
            if codec.is_null() {
                return false;
            }

            let spec = NdkFormatSpec::from_key(cfg);
            let configured = self.try_configure(codec, mime.as_ptr(), spec, true, true)
                || self.try_configure(codec, mime.as_ptr(), spec, true, false)
                || self.try_configure(codec, mime.as_ptr(), spec, false, false);

            if !configured {
                unsafe {
                    let _ = (self.syms.codec_delete)(codec);
                }
                return false;
            }

            if unsafe { (self.syms.codec_start)(codec) } != AMEDIA_OK {
                unsafe {
                    let _ = (self.syms.codec_delete)(codec);
                }
                return false;
            }

            let drain_stop = Arc::new(AtomicBool::new(false));
            let drain_faulted = Arc::new(AtomicBool::new(false));
            let output_produced = Arc::new(AtomicBool::new(false));
            let stop_flag = drain_stop.clone();
            let fault_flag = drain_faulted.clone();
            let produced_flag = output_produced.clone();
            let drain_telemetry = self.telemetry.clone();
            let on_first_frame = self.callbacks.on_first_frame.clone();
            let syms = self.syms;
            let codec_addr = codec as usize;

            let drain_thread = std::thread::Builder::new()
                .name("vela-ndk-drain".into())
                .spawn(move || {
                    let codec_ptr = codec_addr as *mut AMediaCodec;
                    let mut info = AMediaCodecBufferInfo::default();
                    while !stop_flag.load(Ordering::Acquire) {
                        let idx = unsafe {
                            (syms.codec_dequeue_output_buffer)(codec_ptr, &mut info, 4_000)
                        };
                        if idx >= 0 {
                            let release_status = unsafe {
                                if let Some(release_at) = syms.codec_release_output_buffer_at_time {
                                    // Present immediately on Android's CLOCK_MONOTONIC domain so
                                    // SurfaceFlinger never stalls waiting for a cross-host macOS PTS.
                                    release_at(codec_ptr, idx as usize, now_monotonic_ns())
                                } else {
                                    (syms.codec_release_output_buffer)(
                                        codec_ptr,
                                        idx as usize,
                                        true,
                                    )
                                }
                            };
                            if release_status == AMEDIA_OK {
                                produced_flag.store(true, Ordering::Release);
                                let was_first = drain_telemetry.record_output_rendered();
                                if was_first {
                                    let snap = drain_telemetry.snapshot();
                                    on_first_frame(snap.active_width, snap.active_height);
                                }
                            }
                        } else if idx == AMEDIACODEC_INFO_TRY_AGAIN_LATER
                            || idx == AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED
                            || idx == AMEDIACODEC_INFO_OUTPUT_BUFFERS_CHANGED
                        {
                            continue;
                        } else {
                            fault_flag.store(true, Ordering::Release);
                            break;
                        }
                    }
                })
                .ok();

            if drain_thread.is_none() {
                unsafe {
                    let _ = (self.syms.codec_stop)(codec);
                    let _ = (self.syms.codec_delete)(codec);
                }
                return false;
            }

            self.active = Some(ActiveCodec {
                syms: self.syms,
                codec,
                config: cfg,
                drain_stop,
                drain_faulted,
                output_produced,
                drain_thread,
            });
            self.last_submitted = None;
            self.skipped_disposable.clear();
            true
        }

        fn try_configure(
            &self,
            codec: *mut AMediaCodec,
            mime: *const c_char,
            spec: NdkFormatSpec,
            include_operating_rate: bool,
            include_profile: bool,
        ) -> bool {
            let fmt = unsafe { (self.syms.format_new)() };
            if fmt.is_null() {
                return false;
            }
            unsafe {
                (self.syms.format_set_string)(fmt, c"mime".as_ptr(), mime);
                (self.syms.format_set_int32)(fmt, c"width".as_ptr(), spec.width);
                (self.syms.format_set_int32)(fmt, c"height".as_ptr(), spec.height);
                (self.syms.format_set_int32)(fmt, c"max-input-size".as_ptr(), spec.max_input_size);
                (self.syms.format_set_int32)(fmt, c"low-latency".as_ptr(), 1);
                // Qualcomm OMX / MediaTek vendor low-latency keys required on Android 12/HarmonyOS
                // where OMX.qcom ignores standard Codec2 "low-latency" and buffers 3-5 frames.
                (self.syms.format_set_int32)(
                    fmt,
                    c"vendor.qti-ext-dec-low-latency.enable".as_ptr(),
                    1,
                );
                (self.syms.format_set_int32)(
                    fmt,
                    c"vendor.rtc-ext-dec-low-latency.enable".as_ptr(),
                    1,
                );
                (self.syms.format_set_int32)(fmt, c"frame-rate".as_ptr(), spec.frame_rate);
                if include_operating_rate {
                    (self.syms.format_set_int32)(
                        fmt,
                        c"operating-rate".as_ptr(),
                        spec.operating_rate,
                    );
                }
                if include_profile && let Some(profile) = spec.hevc_profile {
                    (self.syms.format_set_int32)(fmt, c"profile".as_ptr(), profile);
                }
                (self.syms.format_set_int32)(fmt, c"priority".as_ptr(), 0);
                if let Some(range) = spec.color_range {
                    (self.syms.format_set_int32)(fmt, c"color-range".as_ptr(), range);
                }
                (self.syms.format_set_int32)(fmt, c"color-standard".as_ptr(), spec.color_standard);
                (self.syms.format_set_int32)(fmt, c"color-transfer".as_ptr(), spec.color_transfer);
            }

            let status =
                unsafe { (self.syms.codec_configure)(codec, fmt, self.window, ptr::null_mut(), 0) };
            unsafe {
                let _ = (self.syms.format_delete)(fmt);
            }
            status == AMEDIA_OK
        }

        /// Returns `false` if the decoder permanently faulted and must fall back to Java MediaCodec.
        fn feed_one(
            &mut self,
            header: VideoFrameHeader,
            payload: &[u8],
            video_cfg: NdkVideoConfig,
        ) -> bool {
            if payload.is_empty() || header.width == 0 || header.height == 0 {
                return true;
            }

            // Only reset consecutive fault counter AFTER the drain thread produced a real output buffer!
            if let Some(act) = self.active.as_ref() {
                if act.output_produced.load(Ordering::Acquire) {
                    self.faults.on_output_produced();
                }
                if act.drain_faulted.load(Ordering::Acquire) {
                    self.active = None;
                    self.last_submitted = None;
                    self.skipped_disposable.clear();
                    self.awaiting_keyframe = true;
                    if self.faults.on_fault() {
                        self.telemetry
                            .fallback_triggered
                            .store(true, Ordering::Release);
                        return false;
                    }
                }
            }

            let target_cfg = DecoderConfigKey::from_header_and_config(header, video_cfg);
            let needs_reconfig = self
                .active
                .as_ref()
                .is_none_or(|act| !act.config.matches_active_codec(&target_cfg));

            if needs_reconfig {
                if !header.is_keyframe() {
                    self.awaiting_keyframe = true;
                    self.request_keyframe_throttled();
                    return true;
                }
                if !self.configure_codec(target_cfg) {
                    self.telemetry
                        .fallback_triggered
                        .store(true, Ordering::Release);
                    return false;
                }
            } else if !header.is_keyframe() {
                if self.awaiting_keyframe {
                    self.request_keyframe_throttled();
                    return true;
                }
                let continuous = is_frame_continuous_with_disposable_skips(
                    self.last_submitted,
                    header,
                    &mut self.skipped_disposable,
                );
                if !continuous {
                    self.awaiting_keyframe = true;
                    self.request_keyframe_throttled();
                    return true;
                }
            }

            let Some(active) = self.active.as_ref() else {
                self.telemetry
                    .fallback_triggered
                    .store(true, Ordering::Release);
                return false;
            };

            let in_idx = unsafe { (self.syms.codec_dequeue_input_buffer)(active.codec, 8_000) };
            if in_idx < 0 {
                if header.is_disposable() {
                    // Dropping a disposable frame on input backpressure NEVER breaks reference chain!
                    self.skipped_disposable
                        .insert((header.gop_id, header.frame_id));
                    return true;
                }
                // Re-arm keyframe recovery on ANY dropped reference frame OR dropped IDR keyframe!
                self.awaiting_keyframe = true;
                self.request_keyframe_throttled();
                return true;
            }

            let mut cap: usize = 0;
            let dst = unsafe {
                (self.syms.codec_get_input_buffer)(active.codec, in_idx as usize, &mut cap)
            };
            if dst.is_null() || payload.len() > cap {
                unsafe {
                    let _ = (self.syms.codec_queue_input_buffer)(
                        active.codec,
                        in_idx as usize,
                        0,
                        0,
                        0,
                        0,
                    );
                }
                self.awaiting_keyframe = true;
                self.request_keyframe_throttled();
                return true;
            }

            unsafe {
                ptr::copy_nonoverlapping(payload.as_ptr(), dst, payload.len());
            }
            let flags = if header.is_keyframe() {
                AMEDIACODEC_BUFFER_FLAG_KEY_FRAME
            } else {
                0
            };
            let status = unsafe {
                (self.syms.codec_queue_input_buffer)(
                    active.codec,
                    in_idx as usize,
                    0,
                    payload.len(),
                    now_monotonic_us(),
                    flags,
                )
            };
            if status != AMEDIA_OK {
                if header.is_disposable() {
                    self.skipped_disposable
                        .insert((header.gop_id, header.frame_id));
                    return true;
                }
                self.awaiting_keyframe = true;
                self.request_keyframe_throttled();
                return true;
            }

            if header.is_keyframe() {
                self.awaiting_keyframe = false;
                self.skipped_disposable.clear();
            }
            self.last_submitted = Some((header.gop_id, header.frame_id));
            self.telemetry.record_submitted(header);
            true
        }
    }

    impl Drop for FeederWorker {
        fn drop(&mut self) {
            // Stop/join `vela-ndk-drain` and stop/delete `AMediaCodec` strictly BEFORE releasing
            // `ANativeWindow` so BufferQueue producer ownership tears down cleanly even on unwind.
            self.active = None;
            if !self.window.is_null() {
                unsafe {
                    (self.syms.window_release)(self.window);
                }
                self.window = ptr::null_mut();
            }
        }
    }

    /// Non-blocking handle to the dedicated native `AMediaCodec` feeder/drain pipeline.
    pub struct NdkVideoDecoder {
        queue: Arc<(Mutex<FeederQueue>, Condvar)>,
        telemetry: Arc<NdkTelemetry>,
        feeder_join: Mutex<Option<std::thread::JoinHandle<()>>>,
    }

    impl NdkVideoDecoder {
        /// Acquires an `ANativeWindow` from a Java `android.view.Surface` and spawns the dedicated
        /// native `vela-ndk-feeder` thread without blocking the calling UI thread on HAL configure.
        ///
        /// # Safety
        /// `jni_env` and `surface` must be valid JNI pointers for the current JNI call.
        pub unsafe fn attach(
            jni_env: *mut c_void,
            surface: *mut c_void,
            initial_config: NdkVideoConfig,
            telemetry: Arc<NdkTelemetry>,
            callbacks: NdkCallbacks,
        ) -> Option<Self> {
            if jni_env.is_null() || surface.is_null() {
                return None;
            }
            let syms = NdkSymbols::get()?;
            if !syms.has_hardware_decoder() {
                return None;
            }

            let window = unsafe { (syms.window_from_surface)(jni_env, surface) };
            if window.is_null() {
                return None;
            }

            telemetry.reset_for_attach();
            let queue = Arc::new((Mutex::new(FeederQueue::new(initial_config)), Condvar::new()));
            let worker_queue = queue.clone();
            let worker_telemetry = telemetry.clone();
            let window_addr = window as usize;

            let spawned = std::thread::Builder::new()
                .name("vela-ndk-feeder".into())
                .spawn(move || {
                    let mut worker = FeederWorker {
                        syms,
                        window: window_addr as *mut ANativeWindow,
                        telemetry: worker_telemetry,
                        callbacks,
                        active: None,
                        last_submitted: None,
                        skipped_disposable: BTreeSet::new(),
                        awaiting_keyframe: true,
                        last_keyframe_req: None,
                        faults: FaultTracker::default(),
                    };

                    let (lock, cvar) = &*worker_queue;
                    loop {
                        let (item, cfg) = {
                            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                            loop {
                                guard.drain_skipped_disposable_into(&mut worker.skipped_disposable);
                                if guard.is_closed() {
                                    break (None, guard.config());
                                }
                                if let Some(next) = guard.pop_next() {
                                    break (Some(next), guard.config());
                                }
                                guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                            }
                        };

                        let Some((header, payload)) = item else {
                            break;
                        };
                        if !worker.feed_one(header, &payload, cfg) {
                            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                            guard.close();
                            break;
                        }
                    }

                    drop(worker);
                });

            let Ok(join_handle) = spawned else {
                unsafe {
                    (syms.window_release)(window);
                }
                return None;
            };

            Some(Self {
                queue,
                telemetry,
                feeder_join: Mutex::new(Some(join_handle)),
            })
        }

        pub fn set_config(&self, cfg: NdkVideoConfig) {
            let (lock, _) = &*self.queue;
            lock.lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_config(cfg);
        }

        pub fn record_skipped_disposable(&self, ids: &[(u32, u32)]) {
            if ids.is_empty() {
                return;
            }
            let (lock, _) = &*self.queue;
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            for &(gop_id, frame_id) in ids {
                q.record_skipped_disposable(gop_id, frame_id);
            }
        }

        /// Enqueues one Annex-B video frame to the dedicated feeder thread without blocking Tokio.
        pub fn submit_frame(&self, header: VideoFrameHeader, payload: Bytes) -> SubmitOutcome {
            if self.telemetry.fallback_triggered.load(Ordering::Acquire) {
                return SubmitOutcome::FallbackToJava;
            }
            if payload.is_empty() || header.width == 0 || header.height == 0 {
                return SubmitOutcome::DroppedAwaitingKeyframe;
            }

            let (lock, cvar) = &*self.queue;
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            let res = q.push_frame(header, payload);
            match res {
                QueuePushOutcome::Enqueued => {
                    cvar.notify_one();
                    SubmitOutcome::Submitted
                }
                QueuePushOutcome::DroppedDisposable => SubmitOutcome::DroppedAwaitingKeyframe,
                QueuePushOutcome::DroppedNeedsKeyframe => {
                    if q.should_request_keyframe_now(Instant::now()) {
                        SubmitOutcome::NeedsKeyframe
                    } else {
                        SubmitOutcome::DroppedAwaitingKeyframe
                    }
                }
                QueuePushOutcome::Closed => SubmitOutcome::FallbackToJava,
            }
        }

        /// Signals asynchronous shutdown of the feeder & drain threads and `ANativeWindow` release
        /// without ever blocking Android's UI thread.
        pub fn request_shutdown(&self) {
            let (lock, cvar) = &*self.queue;
            lock.lock().unwrap_or_else(|e| e.into_inner()).close();
            cvar.notify_all();
        }

        /// Signals shutdown and synchronously joins the feeder thread so `AMediaCodec_stop`/`delete`
        /// and `ANativeWindow_release` complete before another decoder attaches to the same `Surface`.
        /// Holds `feeder_join` across `join()` so concurrent callers also wait until teardown finishes,
        /// and safely skips joining if invoked on the feeder thread itself.
        pub fn shutdown_and_join(&self) {
            self.request_shutdown();
            join_thread_if_not_self(&self.feeder_join);
        }
    }

    impl ManagedVideoDecoder for NdkVideoDecoder {
        fn set_config(&self, cfg: NdkVideoConfig) {
            NdkVideoDecoder::set_config(self, cfg);
        }

        fn record_skipped_disposable(&self, ids: &[(u32, u32)]) {
            NdkVideoDecoder::record_skipped_disposable(self, ids);
        }

        fn submit_frame(&self, header: VideoFrameHeader, payload: Bytes) -> SubmitOutcome {
            NdkVideoDecoder::submit_frame(self, header, payload)
        }

        fn request_shutdown(&self) {
            NdkVideoDecoder::request_shutdown(self);
        }

        fn shutdown_and_join(&self) {
            NdkVideoDecoder::shutdown_and_join(self);
        }
    }

    impl Drop for NdkVideoDecoder {
        fn drop(&mut self) {
            self.shutdown_and_join();
        }
    }
}

#[cfg(target_os = "android")]
pub use imp::{NdkCallbacks, NdkVideoDecoder};

#[cfg(test)]
mod tests {
    use super::*;
    use vela_protocol::{
        VIDEO_FLAG_CHROMA_444, VIDEO_FLAG_DISPOSABLE, VIDEO_FLAG_KEYFRAME, VIDEO_FLAG_TEN_BIT,
    };

    #[test]
    fn decoder_config_key_tracks_ten_bit_chroma_444_fps_and_color_metadata() {
        let base = VideoFrameHeader {
            gop_id: 1,
            frame_id: 1,
            pts_us: 0,
            width: 2560,
            height: 1600,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let ten_bit = VideoFrameHeader {
            flags: VIDEO_FLAG_KEYFRAME | VIDEO_FLAG_TEN_BIT,
            ..base
        };
        let chroma_444 = VideoFrameHeader {
            flags: VIDEO_FLAG_KEYFRAME | VIDEO_FLAG_CHROMA_444,
            ..base
        };
        let both = VideoFrameHeader {
            flags: VIDEO_FLAG_KEYFRAME | VIDEO_FLAG_TEN_BIT | VIDEO_FLAG_CHROMA_444,
            ..base
        };

        let k_base = DecoderConfigKey::from_header(base);
        let k_10 = DecoderConfigKey::from_header(ten_bit);
        let k_444 = DecoderConfigKey::from_header(chroma_444);
        let k_both = DecoderConfigKey::from_header(both);

        assert!(!k_base.is_ten_bit && !k_base.is_chroma_444);
        assert!(k_10.is_ten_bit && !k_10.is_chroma_444);
        assert!(!k_444.is_ten_bit && k_444.is_chroma_444);
        assert!(k_both.is_ten_bit && k_both.is_chroma_444);
        assert_ne!(k_base, k_10);
        assert_ne!(k_base, k_444);
        assert_ne!(k_10, k_444);
        assert_ne!(k_10, k_both);

        // Format spec honors negotiated 60Hz (not hardcoded 120), 10-bit HEVC Main10 profile,
        // and explicit limited vs full color range + BT.2020/PQ metadata.
        let cfg_60_limited = NdkVideoConfig::sanitized(
            60,
            COLOR_RANGE_LIMITED,
            COLOR_STANDARD_BT2020,
            COLOR_TRANSFER_ST2084,
        );
        let spec_10 = NdkFormatSpec::from_key(DecoderConfigKey::from_header_and_config(
            ten_bit,
            cfg_60_limited,
        ));
        assert_eq!(spec_10.frame_rate, 60);
        assert_eq!(spec_10.operating_rate, 60);
        assert_eq!(spec_10.hevc_profile, Some(HEVC_PROFILE_MAIN10));
        assert_eq!(spec_10.color_range, Some(COLOR_RANGE_LIMITED));
        assert_eq!(spec_10.color_standard, COLOR_STANDARD_BT2020);
        assert_eq!(spec_10.color_transfer, COLOR_TRANSFER_ST2084);

        let cfg_default = NdkVideoConfig::default();
        assert_eq!(cfg_default.color_range, COLOR_RANGE_AUTO);
        assert_eq!(
            NdkFormatSpec::from_key(DecoderConfigKey::from_header(base)).color_range,
            None
        );

        let cfg_auto_120 = NdkVideoConfig::sanitized(
            120,
            COLOR_RANGE_AUTO,
            COLOR_STANDARD_BT709,
            COLOR_TRANSFER_SDR_VIDEO,
        );
        let spec_8 =
            NdkFormatSpec::from_key(DecoderConfigKey::from_header_and_config(base, cfg_auto_120));
        assert_eq!(spec_8.frame_rate, 120);
        assert_eq!(spec_8.operating_rate, 120);
        assert_eq!(spec_8.hevc_profile, None);
        assert_eq!(spec_8.color_range, None);
    }

    #[test]
    fn compute_max_input_size_respects_floor_and_resolution() {
        assert_eq!(compute_max_input_size(1280, 720), 2 * 1024 * 1024);
        assert_eq!(compute_max_input_size(2560, 1600), 2560 * 1600);
        assert_eq!(compute_max_input_size(3840, 2160), 3840 * 2160);
    }

    #[test]
    fn feeder_queue_evicts_stale_gop_on_idr_and_skips_disposable_without_idr_storm() {
        let make = |gop_id: u32, frame_id: u32, flags: u8| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: frame_id as u64 * 8_333,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags,
        };

        let mut q = FeederQueue::new(NdkVideoConfig::default());
        for fid in 1..=MAX_FEEDER_QUEUE_FRAMES as u32 {
            let flags = if fid == 2 { VIDEO_FLAG_DISPOSABLE } else { 0 };
            assert_eq!(
                q.push_frame(make(1, fid, flags), Bytes::from_static(b"f")),
                QueuePushOutcome::Enqueued
            );
        }
        assert_eq!(q.len(), MAX_FEEDER_QUEUE_FRAMES);

        // Pushing a disposable frame when full drops cleanly without IDR request
        assert_eq!(
            q.push_frame(make(1, 9, VIDEO_FLAG_DISPOSABLE), Bytes::from_static(b"d")),
            QueuePushOutcome::DroppedDisposable
        );

        // Pushing a reference frame when full evicts queued disposable frame #2 instead of failing!
        assert_eq!(
            q.push_frame(make(1, 10, 0), Bytes::from_static(b"ref")),
            QueuePushOutcome::Enqueued
        );
        let mut skipped = BTreeSet::new();
        q.drain_skipped_disposable_into(&mut skipped);
        assert!(skipped.contains(&(1, 2)));
        assert!(skipped.contains(&(1, 9)));

        // Continuity check accepts frame 3 right after frame 1 when frame 2 was confirmed disposable
        assert!(is_frame_continuous_with_disposable_skips(
            Some((1, 1)),
            make(1, 3, 0),
            &mut skipped
        ));
        // But missing unconfirmed reference frame 4 MUST fail continuity check
        assert!(!is_frame_continuous_with_disposable_skips(
            Some((1, 3)),
            make(1, 5, 0),
            &mut skipped
        ));

        // Fresh IDR from GOP 2 flushes obsolete GOP 1 frames immediately
        assert_eq!(
            q.push_frame(make(2, 11, VIDEO_FLAG_KEYFRAME), Bytes::from_static(b"idr")),
            QueuePushOutcome::Enqueued
        );
        assert_eq!(q.len(), 1);
        let (first, _) = q.pop_next().unwrap();
        assert_eq!((first.gop_id, first.frame_id), (2, 11));
    }

    #[test]
    fn fault_tracker_resets_only_after_real_decoded_output_and_telemetry_tracks_first_frame() {
        let mut faults = FaultTracker::default();
        assert!(!faults.on_fault());
        assert_eq!(faults.count(), 1);
        // Without a real decoded output buffer, the second fault triggers Java fallback!
        assert!(faults.on_fault());
        assert_eq!(faults.count(), 2);

        // After drain produces a real decoded frame, consecutive faults reset cleanly to 0
        faults.on_output_produced();
        assert_eq!(faults.count(), 0);
        assert!(!faults.on_fault());

        let tel = NdkTelemetry::default();
        tel.record_submitted(VideoFrameHeader {
            gop_id: 4,
            frame_id: 99,
            pts_us: 0,
            width: 2800,
            height: 1752,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        });
        assert!(!tel.snapshot().first_frame_rendered);
        assert!(tel.record_output_rendered());
        assert!(!tel.record_output_rendered());
        let snap = tel.snapshot();
        assert!(snap.first_frame_rendered);
        assert_eq!(snap.decoded_frames, 2);
        assert_eq!(
            (
                snap.latest_gop_id,
                snap.latest_frame_id,
                snap.active_width,
                snap.active_height
            ),
            (4, 99, 2800, 1752)
        );
    }

    struct SurfaceTracker {
        active_owners: AtomicU32,
        max_concurrent_owners: AtomicU32,
        total_attached: AtomicU32,
        total_released: AtomicU32,
    }

    impl Default for SurfaceTracker {
        fn default() -> Self {
            Self {
                active_owners: AtomicU32::new(0),
                max_concurrent_owners: AtomicU32::new(0),
                total_attached: AtomicU32::new(0),
                total_released: AtomicU32::new(0),
            }
        }
    }

    impl SurfaceTracker {
        fn acquire(&self) {
            self.total_attached.fetch_add(1, Ordering::SeqCst);
            let now = self.active_owners.fetch_add(1, Ordering::SeqCst) + 1;
            let mut prev_max = self.max_concurrent_owners.load(Ordering::Acquire);
            while now > prev_max {
                match self.max_concurrent_owners.compare_exchange_weak(
                    prev_max,
                    now,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(cur) => prev_max = cur,
                }
            }
        }

        fn release(&self) {
            self.active_owners.fetch_sub(1, Ordering::SeqCst);
            self.total_released.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Host-runnable decoder fixture mirroring `NdkVideoDecoder`'s exact feeder-thread + Drop-join
    /// + `ANativeWindow_release` teardown semantics for deterministic concurrency testing.
    struct TestFeederDecoder {
        queue: Arc<(Mutex<FeederQueue>, std::sync::Condvar)>,
        feeder_join: Mutex<Option<std::thread::JoinHandle<()>>>,
        force_fallback: AtomicBool,
        codec_stopped_before_window_release: Arc<AtomicBool>,
        window_released: Arc<AtomicBool>,
    }

    impl TestFeederDecoder {
        fn spawn(
            surface: Arc<SurfaceTracker>,
            teardown_delay: Duration,
            force_fallback: bool,
        ) -> Self {
            surface.acquire();
            let queue = Arc::new((
                Mutex::new(FeederQueue::new(NdkVideoConfig::default())),
                std::sync::Condvar::new(),
            ));
            let codec_stopped_before_window_release = Arc::new(AtomicBool::new(false));
            let window_released = Arc::new(AtomicBool::new(false));

            let q_bg = queue.clone();
            let codec_stopped_bg = codec_stopped_before_window_release.clone();
            let win_rel_bg = window_released.clone();

            let jh = std::thread::Builder::new()
                .name("test-ndk-feeder".into())
                .spawn(move || {
                    let (lock, cvar) = &*q_bg;
                    loop {
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.is_closed() {
                            break;
                        }
                        if guard.pop_next().is_some() {
                            continue;
                        }
                        drop(cvar.wait(guard).unwrap_or_else(|e| e.into_inner()));
                    }
                    // Simulate HAL AMediaCodec_stop/delete latency before ANativeWindow_release.
                    if !teardown_delay.is_zero() {
                        std::thread::sleep(teardown_delay);
                    }
                    // ActiveCodec drops strictly BEFORE ANativeWindow_release.
                    codec_stopped_bg.store(true, Ordering::Release);
                    surface.release();
                    win_rel_bg.store(true, Ordering::Release);
                })
                .unwrap();

            Self {
                queue,
                feeder_join: Mutex::new(Some(jh)),
                force_fallback: AtomicBool::new(force_fallback),
                codec_stopped_before_window_release,
                window_released,
            }
        }
    }

    impl ManagedVideoDecoder for TestFeederDecoder {
        fn set_config(&self, cfg: NdkVideoConfig) {
            self.queue
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_config(cfg);
        }

        fn record_skipped_disposable(&self, ids: &[(u32, u32)]) {
            let mut q = self.queue.0.lock().unwrap_or_else(|e| e.into_inner());
            for &(gop, fid) in ids {
                q.record_skipped_disposable(gop, fid);
            }
        }

        fn submit_frame(&self, header: VideoFrameHeader, payload: Bytes) -> SubmitOutcome {
            if self.force_fallback.load(Ordering::Acquire) {
                return SubmitOutcome::FallbackToJava;
            }
            let (lock, cvar) = &*self.queue;
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            match q.push_frame(header, payload) {
                QueuePushOutcome::Enqueued => {
                    cvar.notify_one();
                    SubmitOutcome::Submitted
                }
                QueuePushOutcome::DroppedDisposable => SubmitOutcome::DroppedAwaitingKeyframe,
                QueuePushOutcome::DroppedNeedsKeyframe => SubmitOutcome::NeedsKeyframe,
                QueuePushOutcome::Closed => SubmitOutcome::FallbackToJava,
            }
        }

        fn request_shutdown(&self) {
            let (lock, cvar) = &*self.queue;
            lock.lock().unwrap_or_else(|e| e.into_inner()).close();
            cvar.notify_all();
        }

        fn shutdown_and_join(&self) {
            self.request_shutdown();
            join_thread_if_not_self(&self.feeder_join);
        }
    }

    impl Drop for TestFeederDecoder {
        fn drop(&mut self) {
            self.shutdown_and_join();
        }
    }

    #[test]
    fn ndk_slot_fallback_to_java_joins_feeder_strictly_before_java_video_emit_and_drop_joins() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let barrier = CallbackBarrier::new();
        let surface = Arc::new(SurfaceTracker::default());
        let slot = Arc::new(NdkDecoderSlot::<TestFeederDecoder>::new());

        let win_released_cell = Arc::new(Mutex::new(None::<Arc<AtomicBool>>));
        let codec_before_win_cell = Arc::new(Mutex::new(None::<Arc<AtomicBool>>));
        assert!(slot.attach_with(&barrier, || {
            let dec = TestFeederDecoder::spawn(surface.clone(), Duration::from_millis(35), true);
            *win_released_cell.lock().unwrap() = Some(dec.window_released.clone());
            *codec_before_win_cell.lock().unwrap() =
                Some(dec.codec_stopped_before_window_release.clone());
            Some(dec)
        }));
        let win_released = win_released_cell.lock().unwrap().clone().unwrap();
        let codec_before_win = codec_before_win_cell.lock().unwrap().clone().unwrap();

        let hdr = VideoFrameHeader {
            gop_id: 1,
            frame_id: 0,
            pts_us: 1_000,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let payload = Bytes::from_static(b"\x00\x00\x00\x01\x40\x01");

        // Trigger FallbackToJava on Tokio worker; `submit_frame_or_fallback` must synchronously
        // join the feeder thread via `spawn_blocking` BEFORE returning `FallbackToJava` to emit_video.
        let outcome = rt.block_on(slot.submit_frame_or_fallback(&[], hdr, &payload));
        assert_eq!(outcome, Some(SubmitOutcome::FallbackToJava));
        assert!(
            win_released.load(Ordering::Acquire),
            "ANativeWindow_release must complete BEFORE FallbackToJava emits Java video frame"
        );
        assert!(codec_before_win.load(Ordering::Acquire));
        assert!(slot.is_empty());
        assert_eq!(surface.active_owners.load(Ordering::SeqCst), 0);
        assert_eq!(surface.max_concurrent_owners.load(Ordering::SeqCst), 1);

        // Verify Drop alone joins feeder thread cleanly without leaking ANativeWindow.
        let dec_drop = TestFeederDecoder::spawn(surface.clone(), Duration::from_millis(25), false);
        let drop_released = dec_drop.window_released.clone();
        drop(dec_drop);
        assert!(
            drop_released.load(Ordering::Acquire),
            "Drop must join feeder thread and release ANativeWindow before returning"
        );
        assert_eq!(surface.active_owners.load(Ordering::SeqCst), 0);

        // Verify `join_thread_if_not_self` skips self-join without panic/deadlock and preserves
        // the JoinHandle for external joining.
        let slot_self = Arc::new(Mutex::new(None::<std::thread::JoinHandle<()>>));
        let ready = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let self_checked = Arc::new(AtomicBool::new(false));
        {
            let slot_bg = slot_self.clone();
            let ready_bg = ready.clone();
            let checked_bg = self_checked.clone();
            let jh = std::thread::spawn(move || {
                let (lock, cvar) = &*ready_bg;
                let mut g = lock.lock().unwrap();
                while !*g {
                    g = cvar.wait(g).unwrap();
                }
                drop(g);
                join_thread_if_not_self(&slot_bg);
                checked_bg.store(true, Ordering::Release);
            });
            *slot_self.lock().unwrap() = Some(jh);
            let (lock, cvar) = &*ready;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        for _ in 0..200 {
            if self_checked.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(self_checked.load(Ordering::Acquire));
        assert!(
            slot_self.lock().unwrap().is_some(),
            "self-thread call must preserve JoinHandle for external join"
        );
        join_thread_if_not_self(&slot_self);
        assert!(slot_self.lock().unwrap().is_none());

        rt.shutdown_timeout(Duration::from_millis(250));
    }

    #[test]
    fn ndk_slot_serializes_concurrent_attach_detach_disconnect_and_blocks_late_attach() {
        // 1. Race attach (25ms build window) against detach_and_join:
        //    detach must wait on surface_op_lock and never return leaving a stale decoder attached.
        let surface = Arc::new(SurfaceTracker::default());
        let barrier = Arc::new(CallbackBarrier::new());
        let slot = Arc::new(NdkDecoderSlot::<TestFeederDecoder>::new());

        let build_entered = Arc::new(AtomicBool::new(false));
        let slot_a = slot.clone();
        let barrier_a = barrier.clone();
        let surface_a = surface.clone();
        let entered_a = build_entered.clone();
        let attach_thread = std::thread::spawn(move || {
            slot_a.attach_with(&barrier_a, || {
                entered_a.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_millis(25));
                Some(TestFeederDecoder::spawn(
                    surface_a,
                    Duration::from_millis(15),
                    false,
                ))
            })
        });

        for _ in 0..200 {
            if build_entered.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(build_entered.load(Ordering::Acquire));

        // Detach arrives mid-attach: MUST serialize after attach, take the new decoder, and join it!
        slot.detach_and_join();
        assert!(
            slot.is_empty(),
            "detach_and_join must never leave a racing attach's decoder installed"
        );
        assert_eq!(
            surface.active_owners.load(Ordering::SeqCst),
            0,
            "ANativeWindow_release must complete before detach_and_join returns"
        );
        assert!(attach_thread.join().unwrap());
        assert_eq!(surface.max_concurrent_owners.load(Ordering::SeqCst), 1);

        // 2. Race attach against disconnect (`mark_stopped` mid-build):
        //    attach must re-check `stopped` before storing, tear down immediately, and return false.
        let build_entered2 = Arc::new(AtomicBool::new(false));
        let slot_b = slot.clone();
        let barrier_b = barrier.clone();
        let surface_b = surface.clone();
        let entered_b = build_entered2.clone();
        let attach_thread2 = std::thread::spawn(move || {
            slot_b.attach_with(&barrier_b, || {
                entered_b.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_millis(25));
                Some(TestFeederDecoder::spawn(
                    surface_b,
                    Duration::from_millis(15),
                    false,
                ))
            })
        });

        for _ in 0..200 {
            if build_entered2.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(build_entered2.load(Ordering::Acquire));

        // Exact nativeDisconnect sequence: mark_stopped BEFORE detach_and_join.
        barrier.mark_stopped();
        slot.detach_and_join();
        assert!(!attach_thread2.join().unwrap());
        assert!(slot.is_empty());
        assert_eq!(surface.active_owners.load(Ordering::SeqCst), 0);

        // 3. Late attach after disconnect MUST be rejected without even invoking build().
        let late_build_called = Arc::new(AtomicBool::new(false));
        let called_ref = late_build_called.clone();
        assert!(!slot.attach_with(&barrier, || {
            called_ref.store(true, Ordering::SeqCst);
            None
        }));
        assert!(!late_build_called.load(Ordering::SeqCst));
        assert!(slot.is_empty());

        // 4. FallbackToJava racing concurrent detach_and_join: detach MUST wait until
        //    ANativeWindow_release finishes, and concurrent re-attach is never clobbered.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let barrier2 = Arc::new(CallbackBarrier::new());
        let surface2 = Arc::new(SurfaceTracker::default());
        let slot2 = Arc::new(NdkDecoderSlot::<TestFeederDecoder>::new());
        assert!(slot2.attach_with(&barrier2, || {
            Some(TestFeederDecoder::spawn(
                surface2.clone(),
                Duration::from_millis(40),
                true,
            ))
        }));

        let slot2_bg = slot2.clone();
        let hdr = VideoFrameHeader {
            gop_id: 2,
            frame_id: 0,
            pts_us: 2_000,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let payload = Bytes::from_static(b"\x00\x00\x00\x01\x40\x01");
        let payload1 = payload.clone();
        let fb_task =
            rt.spawn(async move { slot2_bg.submit_frame_or_fallback(&[], hdr, &payload1).await });
        std::thread::sleep(Duration::from_millis(5));
        // Concurrent detach during FallbackToJava join MUST NOT return before surface release!
        slot2.detach_and_join();
        assert_eq!(
            surface2.active_owners.load(Ordering::SeqCst),
            0,
            "detach racing FallbackToJava must wait for ANativeWindow_release"
        );
        let fb_outcome = rt.block_on(fb_task).unwrap();
        assert_eq!(fb_outcome, Some(SubmitOutcome::FallbackToJava));
        assert_eq!(surface2.max_concurrent_owners.load(Ordering::SeqCst), 1);

        // Concurrent re-attach while old decoder is falling back must NOT be clobbered!
        assert!(slot2.attach_with(&barrier2, || {
            Some(TestFeederDecoder::spawn(
                surface2.clone(),
                Duration::from_millis(40),
                true,
            ))
        }));
        let slot2_bg2 = slot2.clone();
        let fb_task2 =
            rt.spawn(async move { slot2_bg2.submit_frame_or_fallback(&[], hdr, &payload).await });
        std::thread::sleep(Duration::from_millis(5));
        assert!(slot2.attach_with(&barrier2, || {
            Some(TestFeederDecoder::spawn(
                surface2.clone(),
                Duration::from_millis(10),
                false,
            ))
        }));
        let fb_outcome2 = rt.block_on(fb_task2).unwrap();
        assert!(
            matches!(
                fb_outcome2,
                Some(SubmitOutcome::Submitted | SubmitOutcome::NeedsKeyframe)
            ),
            "concurrent attach during FallbackToJava must never trigger spurious Java fallback (got {fb_outcome2:?})"
        );
        assert!(!slot2.is_empty());
        assert_eq!(
            surface2.max_concurrent_owners.load(Ordering::SeqCst),
            1,
            "Surface BufferQueue must never have >1 concurrent owner (-EBUSY)"
        );

        slot2.detach_and_join();
        assert_eq!(surface2.active_owners.load(Ordering::SeqCst), 0);
        assert_eq!(
            surface2.total_attached.load(Ordering::SeqCst),
            surface2.total_released.load(Ordering::SeqCst)
        );
        rt.shutdown_timeout(Duration::from_millis(250));
    }
}
